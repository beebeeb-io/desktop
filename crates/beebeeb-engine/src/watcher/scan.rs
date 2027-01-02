//! `scan` items split out of `watcher.rs`.

use super::*;

/// Task 2229: a file as the directory listing shows it. On Windows the listing carries all of it
/// ([`list_dir`] opens the folder, never a file), where a stat opens one: ~40 µs each on a Cloud Files
/// sync root. A file still open for writing may list its old size and times until it is closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskStamp {
    pub(super) len: u64,
    pub(super) modified: Option<std::time::SystemTime>,
    #[cfg(target_os = "windows")]
    pub(super) attributes: u32,
    /// Task 2241 (Windows): `ChangeTime` and the file id, so a replacement that keeps size and time, and an
    /// equal-length rewrite with the time set back, are another stamp. RC-d: they come with the folder's
    /// listing ([`list_dir`]), which opens no file; 113 read them through one open per unchanged file on
    /// every pass (12,300-14,564 file operations a second at 41,510 files). Only a path named outside a
    /// listing (the change journal's) is opened for them ([`DiskStamp::of_path`]). `None`: not read.
    pub(super) identity: Option<StampIdentity>,
    #[cfg(unix)]
    pub(super) inode_and_change: (u64, i64, i64),
}

/// `(ChangeTime, file id)`; read on Windows only.
pub type StampIdentity = (i64, u64);

impl DiskStamp {
    /// The stamp `meta` alone gives: on Windows without the identity.
    pub fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(target_os = "windows")]
            attributes: std::os::windows::fs::MetadataExt::file_attributes(meta),
            identity: None,
            #[cfg(unix)]
            inode_and_change: {
                use std::os::unix::fs::MetadataExt;
                (meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
        }
    }

    /// The stamp of one path that no listing was read for (a path the change journal named): `meta` plus,
    /// on Windows, one attribute-only open for the identity. Never called by the walk.
    pub fn of_path(path: &std::path::Path, meta: &std::fs::Metadata) -> Self {
        Self {
            identity: identity_at(path),
            ..Self::of(meta)
        }
    }

    /// What stays with one file or folder while it is renamed: the file id of a listing. `None`: not read.
    #[cfg(not(unix))]
    pub(super) fn entry_id(&self) -> Option<u64> {
        self.identity.map(|(_, id)| id)
    }
    #[cfg(unix)]
    pub(super) fn entry_id(&self) -> Option<u64> {
        Some(self.inode_and_change.0)
    }

    /// The entry is a placeholder and not all of its bytes are on this PC, as its folder's listing says. Asked only of a
    /// stamp from a listing. Always `false` off Windows.
    pub fn is_online_only(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
            const REPARSE_POINT: u32 = 0x400;
            self.attributes & RECALL_ON_DATA_ACCESS != 0 && self.attributes & REPARSE_POINT != 0
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    /// The file is as `seen` recorded it. On Windows a stamp without its identity is never unchanged.
    pub fn unchanged_since(&self, seen: &DiskStamp) -> bool {
        self.unchanged_on(seen, cfg!(target_os = "windows"))
    }

    /// [`DiskStamp::unchanged_since`] for a platform that does (`has_identity`) or does not supply an identity.
    pub(super) fn unchanged_on(&self, seen: &DiskStamp, has_identity: bool) -> bool {
        self == seen && (self.identity.is_some() || !has_identity)
    }
}

#[cfg(not(target_os = "windows"))]
fn identity_at(_path: &std::path::Path) -> Option<StampIdentity> {
    None
}

/// `(ChangeTime, file id)` of `path` through a no-data handle that never follows a reparse point, the same
/// two values its folder's listing carries; `None` when it cannot be opened or read.
#[cfg(target_os = "windows")]
fn identity_at(path: &std::path::Path) -> Option<StampIdentity> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, BY_HANDLE_FILE_INFORMATION,
        FILE_BASIC_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .ok()?;
    let handle = HANDLE(file.as_raw_handle());
    let mut basic = FILE_BASIC_INFO::default();
    let mut index = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: each struct is the one its call fills and `basic`'s size is passed; `handle` is open for the calls.
    unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
        .ok()?;
        GetFileInformationByHandle(handle, &mut index).ok()?;
    }
    Some((
        basic.ChangeTime,
        (u64::from(index.nFileIndexHigh) << 32) | u64::from(index.nFileIndexLow),
    ))
}

/// What a folder's listing says an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ListedKind {
    Dir,
    File,
    /// A symlink or a junction: never followed, never sent.
    Link,
    /// A socket, a device.
    #[cfg_attr(target_os = "windows", allow(dead_code))] // the Windows listing has no such kind
    Other,
}

/// One entry of a folder, from its listing alone.
#[derive(Debug)]
pub(super) struct Listed {
    pub(super) name: std::ffi::OsString,
    pub(super) kind: ListedKind,
    pub(super) stamp: DiskStamp,
}

/// The entries of `dir` with each one's [`DiskStamp`], reading the folder only.
#[cfg(not(target_os = "windows"))]
pub(super) fn list_dir(dir: &std::path::Path) -> std::io::Result<Vec<Listed>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        // One bad entry (a racing delete) never ends the listing; the next pass sees it again.
        let Ok(entry) = entry else {
            tracing::debug!("enumeration scan: dir entry error; skipping");
            continue;
        };
        // The entry's own metadata never follows a link, so a symlink is listed as one.
        let Ok(meta) = entry.metadata() else {
            tracing::debug!("enumeration scan: stat failed; skipping entry");
            continue;
        };
        let ft = meta.file_type();
        let kind = if ft.is_symlink() {
            ListedKind::Link
        } else if ft.is_dir() {
            ListedKind::Dir
        } else if ft.is_file() {
            ListedKind::File
        } else {
            ListedKind::Other
        };
        out.push(Listed {
            name: entry.file_name(),
            kind,
            stamp: DiskStamp::of(&meta),
        });
    }
    Ok(out)
}

/// The entries of `dir` with each one's [`DiskStamp`], identity included, reading the folder only: one
/// folder handle and `FileIdBothDirectoryInfo` (what `FindNextFile` costs; task 2241's own plan). The
/// kinds are the ones `std` tells from the same listing: a reparse point with a name-surrogate tag is a
/// link, a Cloud Files placeholder is a file or a folder.
#[cfg(target_os = "windows")]
pub(super) fn list_dir(dir: &std::path::Path) -> std::io::Result<Vec<Listed>> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo, GetFileInformationByHandleEx,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    const DIRECTORY: u32 = 0x10;
    const REPARSE_POINT: u32 = 0x400;
    /// The reparse tag bit of a symlink or a junction (what `std` calls a symlink).
    const NAME_SURROGATE: u32 = 0x2000_0000;
    /// `FILE_ID_BOTH_DIR_INFO` up to `FileName`: NextEntryOffset 0, LastWriteTime 24, ChangeTime 32,
    /// EndOfFile 40, FileAttributes 56, FileNameLength 60, EaSize (the reparse tag of a reparse point) 64,
    /// FileId 96.
    const HEADER: usize = 104;
    let folder = std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(dir)?;
    // 64 KB, 8-byte aligned as the records are.
    let mut words = vec![0u64; 8 * 1024];
    let size = words.len() * 8;
    let mut out = Vec::new();
    let mut class = FileIdBothDirectoryRestartInfo;
    loop {
        // SAFETY: `words` is `size` writable bytes and outlives the synchronous call; `folder` is open.
        let read = unsafe {
            GetFileInformationByHandleEx(
                HANDLE(folder.as_raw_handle()),
                class,
                words.as_mut_ptr().cast(),
                size as u32,
            )
        };
        if let Err(e) = read {
            if e.code() == ERROR_NO_MORE_FILES.to_hresult() {
                return Ok(out);
            }
            return Err(e.into());
        }
        class = FileIdBothDirectoryInfo;
        // SAFETY: the same live allocation of `size` bytes, read as bytes.
        let buf = unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), size) };
        let mut at = 0usize;
        while let Some(rec) = buf.get(at..).filter(|rec| rec.len() >= HEADER) {
            let u32_at = |o: usize| u32::from_le_bytes(rec[o..o + 4].try_into().unwrap());
            let i64_at = |o: usize| i64::from_le_bytes(rec[o..o + 8].try_into().unwrap());
            let Some(name) = rec.get(HEADER..HEADER + u32_at(60) as usize) else {
                break;
            };
            let name: Vec<u16> = name.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            const DOT: u16 = b'.' as u16;
            if name != [DOT] && name != [DOT, DOT] {
                let attributes = u32_at(56);
                let kind = if attributes & REPARSE_POINT != 0 && u32_at(64) & NAME_SURROGATE != 0 {
                    ListedKind::Link
                } else if attributes & DIRECTORY != 0 {
                    ListedKind::Dir
                } else {
                    ListedKind::File
                };
                out.push(Listed {
                    name: std::ffi::OsString::from_wide(&name),
                    kind,
                    stamp: DiskStamp {
                        len: i64_at(40) as u64,
                        modified: filetime(i64_at(24)),
                        attributes,
                        identity: Some((i64_at(32), i64_at(96) as u64)),
                    },
                });
            }
            let next = u32_at(0) as usize;
            if next == 0 {
                break;
            }
            at += next;
        }
    }
}

/// M12: one entry of a backed-up folder, from its listing alone.
#[cfg(target_os = "windows")]
#[derive(Debug)]
pub(crate) struct BackupListed {
    pub(crate) is_file: bool,
    pub(crate) is_dir: bool,
    /// Its bytes (a folder's: its entries) are on this PC. `false` for another cloud provider's online-only item.
    pub(crate) local: bool,
    pub(crate) size: u64,
    pub(crate) modified: Option<std::time::SystemTime>,
    /// 0 on a file system that keeps none.
    pub(crate) change_time: i64,
}

/// M12: the entries of `dir` by name, each with its change time, reading the folder only ([`list_dir`]).
#[cfg(target_os = "windows")]
pub(crate) fn list_for_backup(dir: &std::path::Path) -> std::io::Result<Vec<(String, BackupListed)>> {
    /// FILE_ATTRIBUTE_OFFLINE, _RECALL_ON_OPEN and _RECALL_ON_DATA_ACCESS: core's rule for "not local".
    const NOT_LOCAL: u32 = 0x1000 | 0x0004_0000 | 0x0040_0000;
    let listed = list_dir(dir)?.into_iter().map(|entry| {
        let stamp = entry.stamp;
        let item = BackupListed {
            is_file: entry.kind == ListedKind::File,
            is_dir: entry.kind == ListedKind::Dir,
            local: stamp.attributes & NOT_LOCAL == 0,
            size: stamp.len,
            modified: stamp.modified,
            change_time: stamp.identity.map_or(0, |(change_time, _)| change_time),
        };
        (entry.name.to_string_lossy().into_owned(), item)
    });
    Ok(listed.collect())
}

/// M12: the change time of one file, read from the file itself (a listing can be behind).
#[cfg(target_os = "windows")]
pub(crate) fn change_time_of(file: &std::path::Path) -> Option<i64> {
    identity_at(file).map(|(change_time, _)| change_time)
}

/// A Windows file time (100 ns since 1601) as the `SystemTime` `std` makes of it.
#[cfg(target_os = "windows")]
fn filetime(ticks: i64) -> Option<std::time::SystemTime> {
    const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
    let since = ticks - UNIX_EPOCH_TICKS;
    let span = Duration::new(
        since.unsigned_abs() / 10_000_000,
        (since.unsigned_abs() % 10_000_000) as u32 * 100,
    );
    if since >= 0 {
        std::time::UNIX_EPOCH.checked_add(span)
    } else {
        std::time::UNIX_EPOCH.checked_sub(span)
    }
}

/// The key of a settled file: a number for its path, which no path can be read back from. Two paths may share one:
/// what is kept under it carries the file id and the change time, so one never passes for the other.
pub(super) fn path_key(path: &std::path::Path) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}

/// What the entry of a settled file is.
enum Item {
    /// An id of the usual form, 16 bytes; only when it prints back to exactly the same text.
    Uuid([u8; 16]),
    Other(Box<str>),
    /// An ordinary file, and where it was seen.
    Ordinary(Box<std::path::Path>),
    /// An ordinary file seen at two places at once (a hard link): never handled as deleted.
    TwoPlaces,
}

impl Item {
    /// The item `id`, in the least space that gives the same text back.
    fn named(id: &str) -> Self {
        match uuid::Uuid::parse_str(id) {
            Ok(uuid) if uuid.hyphenated().to_string() == id => Self::Uuid(uuid.into_bytes()),
            _ => Self::Other(id.into()),
        }
    }

    /// The id as the entry names it; `None` for an ordinary file.
    fn id(&self) -> Option<String> {
        match self {
            Self::Uuid(bytes) => Some(uuid::Uuid::from_bytes(*bytes).hyphenated().to_string()),
            Self::Other(id) => Some(id.to_string()),
            Self::Ordinary(_) | Self::TwoPlaces => None,
        }
    }
}

/// 0.9.5: which item the entry of each settled file names, by the file id of the listing, with the row stamp at its place
/// then. Once the entry is deleted nothing on this PC says it any more, and the row at its place can be another item's: a
/// copy that was left behind, or two items of one name.
#[derive(Default)]
pub(super) struct Entries(HashMap<u64, (u64, Item)>);

impl Entries {
    /// `file` was found settled with the listing `disk` and the row stamp `row`. An entry is asked once a run, and again
    /// when the row at its place changed: one open for its attributes.
    pub(super) fn saw(&mut self, file: &std::path::Path, disk: &DiskStamp, row: u64) {
        use crate::unknown_check::{EntryIdentity, entry_identity_at};
        let Some(id) = disk.entry_id() else { return };
        if self.knows(disk, row) || matches!(self.0.get(&id), Some((_, Item::TwoPlaces))) {
            return;
        }
        let item = match entry_identity_at(file) {
            EntryIdentity::Names(item) => Item::named(&item),
            EntryIdentity::NotPlaceholder => match self.0.get(&id) {
                Some((_, Item::Ordinary(before))) if **before != *file && !is_gone(before) => Item::TwoPlaces,
                _ => Item::Ordinary(file.into()),
            },
            EntryIdentity::Nameless | EntryIdentity::Unreadable => {
                self.0.remove(&id);
                return;
            }
        };
        self.0.insert(id, (row, item));
    }

    /// Whether the entry listed as `disk` was asked while the row stamp at its place was `row`, and named an item.
    pub(super) fn knows(&self, disk: &DiskStamp, row: u64) -> bool {
        disk.entry_id()
            .and_then(|id| self.0.get(&id))
            .is_some_and(|(seen, item)| *seen == row && matches!(item, Item::Uuid(_) | Item::Other(_)))
    }

    /// The id the entry of the file `file` named; `None`: it was an ordinary file, or it is not known.
    pub(super) fn id_of(&self, file: u64) -> Option<String> {
        self.0.get(&file)?.1.id()
    }

    /// The files that are gone from `settled` are forgotten, once they are many.
    fn sweep(&mut self, settled: &HashMap<u64, (DiskStamp, u64)>) {
        if self.0.len() > 2 * settled.len() + 10_000 {
            let known: std::collections::HashSet<u64> =
                settled.values().filter_map(|(disk, _)| disk.entry_id()).collect();
            self.0.retain(|id, _| known.contains(id));
        }
    }
}

/// Which files a walk settles from their listing and their row alone, without a look at the file itself: online-only files
/// whose row says the same. It is what `classify_local_path_verdict` finds for them, without its opens.
#[derive(Clone, Copy, Debug)]
pub(super) struct ByListing {
    /// The walk goes over the whole tree, and an earlier one learned the place of every item.
    plain_walk: bool,
    /// Some place waits for a rename or for the removal of an original: each path is asked.
    waits: bool,
}

impl ByListing {
    /// Asked once, before the walk. `whole`: it goes over the whole tree.
    pub(super) fn before_walk(db: &crate::state_db::StateDb, whole: bool) -> Self {
        Self {
            plain_walk: whole && db.places_known().unwrap_or(false),
            waits: db.any_place_waits().unwrap_or(true),
        }
    }

    /// The same once this walk found a rename itself.
    pub(super) fn or_waits(self, waits: bool) -> Self {
        Self {
            waits: self.waits || waits,
            ..self
        }
    }

    /// Whether the file at `rel`, `len` long in its listing, is settled. `listed_online_only`:
    /// [`DiskStamp::is_online_only`]; `row_online_only`: [`crate::state_db::RowSeen::online_only`]. Every doubt is a no.
    pub(super) fn settles(
        &self,
        db: &crate::state_db::StateDb,
        rel: &str,
        listed_online_only: bool,
        len: u64,
        row_online_only: Option<i64>,
    ) -> bool {
        self.plain_walk
            && listed_online_only
            && row_online_only.is_some_and(|size| i64::try_from(len) == Ok(size))
            && !crate::engine_bridge::is_ignored_finder_name(rel.rsplit('/').next().unwrap_or(rel))
            && (!self.waits
                || (matches!(db.is_kept_original_pending(rel), Ok(false))
                    && matches!(db.is_vacated_by_pending_rename(rel), Ok(None))
                    && matches!(db.is_old_place_vacated_by_pending_rename(rel), Ok(None))))
    }
}

/// Task 2229: the files a pass found settled or held ([`ScanDispatch::Settled`]), with the disk stamp
/// and the row stamp seen before classifying them. A later pass skips a file whose two stamps
/// are both unchanged. The scan used to classify every file on every pass (about five handle
/// opens each), which kept a core busy on a 37k-file sync root. Cleared every
/// [`FULL_RECHECK_INTERVAL`].
#[derive(Default)]
pub struct ScanMemo {
    /// Under the [`path_key`] of each place: the whole paths of a large library take far more memory.
    pub(super) settled: HashMap<u64, (DiskStamp, u64)>,
    /// 0.9.5: the item each of their entries names.
    pub(super) entries: Entries,
    /// The folders with files that were settled from their listing, whose entries are still to be asked which item they
    /// name ([`ask_entries`]).
    pub(super) to_ask: std::collections::BTreeSet<PathBuf>,
    /// The folder [`ask_entries`] is in, and the last name it asked there.
    asking: Option<(PathBuf, std::ffi::OsString)>,
    /// R3: untracked placeholders recorded once for the mark retry, with the listing seen then; a later
    /// pass with the same listing does not classify them again.
    pub(super) untracked: HashMap<PathBuf, DiskStamp>,
    pub(super) since: Option<Instant>,
    /// Files classified by the last pass.
    pub classified: usize,
    /// Files the last pass skipped as settled and unchanged.
    pub skipped: usize,
    /// dc-166: folders and files the last pass looked at (0: it opened nothing).
    pub visited: usize,
    /// The folders among `visited`, and those asked which folder they are: for the line at the end of a full walk.
    pub(super) folders_seen: usize,
    pub(super) folders_opened: usize,
    /// What set `owe_full` between two ticks, for the same line.
    pub(super) owed_why: Option<&'static str>,
    /// The reason in the last such line, and when it was written.
    pub(super) walk_told: Option<(&'static str, Instant)>,
    /// dc-166: files the last pass queued nothing for and must ask again (a change feed would not name them).
    pub(super) retry: std::collections::HashSet<PathBuf>,
    /// The places ([`suppression::key`]) of deleted files where the last pass found a file it could not read, so whether
    /// that is the item put back is not known. Each is in `retry` too, so every pass asks it again.
    pub(super) unjudged: std::collections::HashSet<PathBuf>,
    /// dc-166: the last pass left work only a full walk finds (the per-pass upload cap, a folder not scaffolded yet).
    pub(super) owe_full: bool,
    /// 0.9.4: a full walk began before the account's list was in: one more is owed once it is, not every tick until then.
    pub(super) owe_listed: bool,
    /// 0.9.7: a full walk saw folders of shares before the list of shares was in: one more is owed once it is.
    pub(super) owe_shares: bool,
    /// dc-166: the enabled backup folders the last pass saw; a change (a folder enabled again) walks everything.
    pub(super) backup_keys: Option<std::collections::HashSet<String>>,
    /// 0.9.4: the folders of this run, for the ones made or deleted on this PC.
    pub(super) folders: local_folders::Folders,
    /// 0.9.4: the synced files the last full walk did not find.
    pub(super) missing: super::missing_files::MissingFiles,
    /// 0.9.4: the folders whose placeholder was asked which folder it is: the listing's file id, and the row at the
    /// place then. Kept for the whole run: no folder is opened again while both are the same.
    pub(super) asked_folders: HashMap<PathBuf, (u64, String)>,
    /// 0.9.4: more renames were found than one pass sends.
    pub(super) renames_left: bool,
    /// 0.9.4: full walks in a row that could not read every folder, or (0.9.7) began before the list of shares was in.
    pub(super) unread_walks: u32,
}

#[cfg(any(test, feature = "test-support"))]
impl ScanMemo {
    /// As if the last full pass ran `by` earlier.
    pub fn age_by(&mut self, by: Duration) {
        self.since = self.since.and_then(|since| since.checked_sub(by));
    }
}

/// Asked right before the changed bytes of the synced file `file_id` are queued: whether the file is held back this time.
/// Only on Windows, for a file that was sent while a program had it open and that the start could not judge
/// (`windows_cf::after_a_stop`). It is held while that is so, and when it was put right just now; the caller then answers
/// [`ScanDispatch::NotQueued`], so the next pass asks again.
pub(super) fn held_before_sending(bridge: &EngineBridge, sync_root: &std::path::Path, file_id: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        use crate::windows_cf::after_a_stop::{Judged, judge_before_sending};
        // An engine that stops changes nothing on the disk any more, and sends nothing.
        if bridge.is_stopping() {
            return true;
        }
        match judge_before_sending(bridge.db(), sync_root, file_id) {
            Judged::RealChange => false,
            Judged::PutRight { emptied } => {
                if emptied {
                    tracing::info!("after a stop: a file sent while open was looked at and emptied");
                }
                true
            }
            Judged::NotYet(reason) => {
                tracing::debug!(reason, "after a stop: a file sent while open is looked at again later");
                true
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (bridge, sync_root, file_id);
        false
    }
}

/// The CREATE trigger. Every [`SCAN_INTERVAL`] (debounced by awaiting each walk
/// before scheduling the next), recursively walk `sync_root`, run the shared
/// [`EngineBridge::classify_local_path`] on every regular file not found settled
/// with the same listing and row before ([`ScanMemo`]), and upload the
/// survivors (genuinely-new plain files). This is what catches a file a foreign
/// process drops into the sync root — the case the CF NOTIFY callbacks miss
/// entirely (see module docs).
///
/// Why a scan and not just the callbacks: reading the disk always works; it does
/// not depend on any filter callback firing. The cost is a recursive `read_dir`
/// every 8s plus one indexed row read per file: a file found settled is skipped
/// while its listing and its row are unchanged ([`ScanMemo`], task 2229 — classifying
/// all 37k files of one sync root on every pass kept a core busy). The heavy lifting
/// (the walk + classify + the synchronous `queue_finder_create`, which touches the
/// SQLite DB and stages bytes) runs inside [`tokio::task::spawn_blocking`] so it
/// never stalls the async runtime.
///
/// Dedupe: `queue_finder_create` writes the file's `Uploading` row
/// synchronously before it returns, so a file queued by scan N is a tracked
/// file for scan N+1: `classify_local_path` takes it to `classify_tracked_edit`,
/// which queues nothing while its upload is queued and, once it landed, only a
/// change of its bytes (task 1640). Task 1640 (follow-up): there used to be an
/// `in_flight` set of the paths a scan had queued, skipped until they left the
/// disk. Since the row is written before the queue call returns, it guarded no
/// window, but it kept a just-uploaded file from ever being classified again, so
/// an atomic save of it (no change notification) waited for a restart. Removed.
pub(super) async fn scan_loop(
    bridge: Arc<EngineBridge>,
    sync_root: PathBuf,
    mut shutdown_rx: tokio::sync::oneshot::Receiver<()>,
) {
    use super::change_feed::{set_changes_pending, Gathered, GATHER_INTERVAL};
    let mut memo = ScanMemo::default();
    // dc-166: opened on the first pass (blocking I/O), kept across passes.
    let mut feed: Option<Gathered> = None;
    let mut last_tick = std::time::SystemTime::now();
    set_changes_pending(false);
    // Lives as long as this loop: the placeholder pass waits only for a journal that somebody reads.
    let journal = local_folders::start(&sync_root);
    loop {
        // Wait one interval OR a shutdown signal. We sleep FIRST so the very
        // first scan happens one interval after startup — by then the initial
        // `seed_placeholders` + first sync tick have run, so the DB rows that
        // filter-3 needs to suppress just-downloaded files are already present.
        // RC5-1: meanwhile the feed is read every GATHER_INTERVAL and what it named is held for the scan, so the
        // status says a change is waiting from the moment the journal has it; the scan keeps its own interval
        // (a copied file has those seconds to finish landing).
        let scan_due = tokio::time::Instant::now() + SCAN_INTERVAL;
        loop {
            let wake = scan_due.min(tokio::time::Instant::now() + GATHER_INTERVAL);
            tokio::select! {
                biased;
                _ = &mut shutdown_rx => {
                    tracing::debug!("enumeration scan loop shutting down");
                    set_changes_pending(false);
                    local_folders::set_scan_runs(false);
                    // A step that runs while the app stops does not wait for a scan that never comes.
                    bridge.trash_hold.scans_run(false);
                    return;
                }
                _ = tokio::time::sleep_until(wake) => {}
            }
            if tokio::time::Instant::now() >= scan_due {
                break;
            }
            let Some(mut gathering) = feed.take() else { continue };
            let noting = std::mem::take(&mut memo);
            let reading = journal.begins();
            let bridge_for_places = bridge.clone();
            let root_for_places = sync_root.clone();
            match tokio::task::spawn_blocking(move || {
                gathering.gather();
                // 0.9.5: from now until the scan handles it, the placeholder pass does not make a deleted file again.
                hold_deleted(&last_places(
                    &bridge_for_places,
                    &root_for_places,
                    &noting,
                    gathering.deleted(),
                ));
                (noting, gathering)
            })
            .await
            {
                Ok((kept, mut gathered)) => {
                    memo = kept;
                    set_changes_pending(gathered.named());
                    if memo.folders.note(&bridge, gathered.take_folders()) {
                        memo.owe_full = true;
                        memo.owed_why.get_or_insert("folders changed");
                    }
                    // What went while the scan ran is known now.
                    local_folders::set_scan_runs(false);
                    // After `note`: the folders this reading named are held before the placeholder pass goes on.
                    journal.taken(reading);
                    feed = Some(gathered);
                }
                // As for a scan: the memo and the feed are lost, with the changes and the deletes it held. The next pass
                // opens a new one, which starts at now, so that pass walks everything.
                Err(e) => {
                    local_folders::set_scan_runs(false);
                    local_folders::hold_deletes(Default::default());
                    memo.owe_full = true;
                    memo.owed_why.get_or_insert("changes unknown");
                    tracing::warn!(error = %e, "change feed read panicked; continuing");
                }
            }
        }

        // dc-174: a tick far later than the interval means the machine slept; the journal may have
        // wrapped meanwhile, so walk everything now rather than at the next hourly backstop.
        let now = std::time::SystemTime::now();
        if now.duration_since(last_tick).is_ok_and(|gap| gap >= SCAN_INTERVAL * 4) {
            memo.owe_full = true;
            memo.owed_why.get_or_insert("sleep");
        }

        // Run the blocking walk + classify + queue off the async runtime.
        // `bridge`/`sync_root` are cheap to clone (Arc + PathBuf).
        let bridge_for_scan = bridge.clone();
        let root_for_scan = sync_root.clone();
        let mut memo_for_scan = std::mem::take(&mut memo);
        let feed_for_scan = feed.take();
        let scan_began = Instant::now();
        local_folders::set_scan_runs(true);
        match tokio::task::spawn_blocking(move || {
            let mut feed = feed_for_scan.unwrap_or_else(|| Gathered::new(super::change_feed::open(&root_for_scan)));
            scan_tick(&bridge_for_scan, &root_for_scan, &mut memo_for_scan, &mut feed);
            (memo_for_scan, feed)
        })
        .await
        {
            Ok((kept, kept_feed)) => {
                bridge.trash_hold.scan_ended(scan_began);
                // A scan that stopped at its cap for new uploads has not looked at everything.
                if !kept.owe_full && !kept.owe_listed {
                    bridge.trash_hold.look_ended(scan_began, kept.unjudged.clone());
                }
                memo = kept;
                // RC5-1: what was waiting has been looked at (and queued) now; only what came in since still waits.
                set_changes_pending(kept_feed.named());
                feed = Some(kept_feed);
            }
            // The blocking task panicked — log and continue. Never let one bad
            // scan kill the loop. The memo and the feed are lost: the next pass classifies every file. 0.9.5: the
            // deletes it had not handled are lost too. That walk finds the files missing, and they come back.
            Err(e) => {
                local_folders::set_scan_runs(false);
                local_folders::hold_deletes(Default::default());
                tracing::warn!(error = %e, "enumeration scan task panicked; continuing");
            }
        }
        // Counted from the scan's end: a walk longer than the gap above was taken for sleep, and each long walk of a
        // large library was followed at once by another. A machine that slept during the scan loses nothing: a journal
        // that wrapped meanwhile answers `Unknown` at the next take, and that walks everything.
        last_tick = std::time::SystemTime::now();
    }
}

/// dc-166: one tick of [`scan_loop`]. A full walk when the backstop is due ([`FULL_RECHECK_INTERVAL`]),
/// when the last pass owes one, when the enabled backup folders changed, or when `feed` cannot say what
/// changed; otherwise only what `feed` named plus the files left to ask again, and, when that is nothing,
/// no pass at all: an idle tick opens no file under the sync root, except the entries still to be asked after a walk
/// ([`ask_entries`]).
pub fn scan_tick(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    memo: &mut ScanMemo,
    feed: &mut dyn super::change_feed::ChangeFeed,
) {
    use super::change_feed::Changes;
    // Taken before the walk, so a change made while it runs is named next tick.
    let changes = feed.take();
    // Before the walk, while the memo says what the last pass saw.
    handle_deleted(bridge, sync_root, memo, &feed.take_deleted());
    memo.entries.sweep(&memo.settled);
    memo.missing.look(bridge, sync_root);
    // Why a full walk runs, for the line at its end only: the first reason that holds. What decides is `full` below.
    let mut why = memo.owed_why.take().or(memo.owe_full.then_some("left work"));
    if memo.missing.walk_is_due() {
        memo.owe_full = true;
        why = why.or(Some("files missing"));
    }
    if memo.folders.note(bridge, feed.take_folders()) {
        memo.owe_full = true;
        why = why.or(Some("folders changed"));
    }
    let list_is_in = || matches!(bridge.db().get_sync_cursor(), Ok(Some(_)));
    let backstop = memo.since.is_none_or(|since| since.elapsed() >= FULL_RECHECK_INTERVAL);
    // An item with no entry waits for one full walk (R17), which settles nothing before the account's list is in.
    let full = backstop
        || memo.owe_full
        || ((memo.owe_listed || bridge.wants_a_walk_for_an_entry()) && list_is_in())
        || (memo.owe_shares && super::shares_are_in(bridge))
        || changes == Changes::Unknown
        || backup_keys_changed(bridge, memo);
    if full {
        let why = match why {
            _ if memo.since.is_none() => "start",
            Some(why) => why,
            None if changes == Changes::Unknown => "changes unknown",
            None if backstop => "due by time",
            None if memo.owe_listed && list_is_in() => "list in",
            None if memo.owe_shares && super::shares_are_in(bridge) => "list in",
            None if bridge.wants_a_walk_for_an_entry() && list_is_in() => "entry missing",
            None => "backup folders changed",
        };
        let started = Instant::now();
        memo.folders.begin_full_walk();
        run_scan(bridge, sync_root, memo, None);
        let took = started.elapsed();
        memo.folders.settle(bridge, sync_root, true);
        // Short walks for one reason in a row (no change journal, a large first upload: one every pass) are told once an
        // hour, or they would push every other line out of the log.
        let told = took < SCAN_INTERVAL
            && memo.walk_told.is_some_and(|(last, at)| last == why && at.elapsed() < FULL_RECHECK_INTERVAL);
        if !told {
            memo.walk_told = Some((why, Instant::now()));
            // `opened_count`: the files looked at past their listing, and the placeholder folders asked which folder they
            // are. The settling of the folders after the walk is in neither number.
            tracing::info!(
                why,
                elapsed_ms = took.as_millis() as u64,
                folder_count = memo.folders_seen,
                item_count = memo.visited,
                opened_count = memo.classified + memo.folders_opened,
                "enumeration scan: full walk ended"
            );
            // What the walk held is dropped; `scan_loop` runs this off the async workers.
            crate::give_back::after("walk");
        }
        return;
    }
    let mut paths = match changes {
        Changes::Paths(paths) => paths,
        _ => std::collections::BTreeSet::new(),
    };
    paths.extend(memo.retry.drain());
    if paths.is_empty() && !memo.renames_left {
        memo.classified = 0;
        memo.skipped = 0;
        memo.visited = 0;
        memo.folders.settle(bridge, sync_root, false);
        return ask_entries(memo);
    }
    run_scan(bridge, sync_root, memo, Some(&paths));
    memo.folders.settle(bridge, sync_root, false);
    ask_entries(memo);
}

/// How many entries one tick asks which item they name; the next tick goes on after the last one.
const ENTRIES_ASKED_PER_TICK: usize = 1_000;

/// Asks some of the online-only files that a walk settled from their listing which item their entry names, so that a
/// delete nobody told of can be tied to its item ([`handle_deleted`]). A folder that cannot be listed is left out: a later
/// walk that settles files in it names it again.
fn ask_entries(memo: &mut ScanMemo) {
    let mut asked = 0usize;
    while asked < ENTRIES_ASKED_PER_TICK {
        let (folder, mut last) = match memo.asking.take() {
            Some((folder, last)) => (folder, Some(last)),
            None => match memo.to_ask.pop_first() {
                Some(folder) => (folder, None),
                None => return,
            },
        };
        let Ok(mut listed) = list_dir(&folder) else { continue };
        // By name, so a folder of any size goes on after the last one asked, also when that one named no item.
        listed.sort_by(|a, b| a.name.cmp(&b.name));
        let from = last.as_ref().map_or(0, |last| listed.partition_point(|entry| entry.name <= *last));
        for entry in listed.drain(from..) {
            if entry.kind != ListedKind::File || !entry.stamp.is_online_only() {
                continue;
            }
            let path = folder.join(&entry.name);
            let Some((seen, row)) = memo.settled.get(&path_key(&path)) else { continue };
            if !entry.stamp.unchanged_since(seen) || memo.entries.knows(&entry.stamp, *row) {
                continue;
            }
            if asked == ENTRIES_ASKED_PER_TICK {
                memo.asking = last.map(|last| (folder, last));
                return;
            }
            memo.entries.saw(&path, &entry.stamp, *row);
            asked += 1;
            last = Some(entry.name);
        }
    }
}

/// 0.9.5: where the last passes saw the files `gone` (file ids of the listing), one place each. A file whose place is not
/// certain is left out.
pub(super) fn last_places(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    memo: &ScanMemo,
    gone: &std::collections::BTreeSet<u64>,
) -> HashMap<u64, PathBuf> {
    gone.iter()
        .filter_map(|file| Some((*file, last_place(bridge, sync_root, memo, *file)?)))
        .collect()
}

/// The place of an item's entry comes from its row (a placeholder has no hard link, so there is one), an ordinary file's
/// is where it was seen. It counts only when this very file was settled there, with the row its entry was asked with.
fn last_place(bridge: &EngineBridge, sync_root: &std::path::Path, memo: &ScanMemo, file: u64) -> Option<PathBuf> {
    use crate::engine_bridge::{entry_place, item_id_of};
    let (row, item) = memo.entries.0.get(&file)?;
    let place = match item {
        Item::Uuid(_) | Item::Other(_) => {
            let db = bridge.db();
            let entry = db.get_file(&item_id_of(db, &item.id()?).ok()?).ok()??;
            entry_place(db, sync_root, &entry.file_id, &entry.path)?
        }
        Item::Ordinary(path) => path.to_path_buf(),
        Item::TwoPlaces => return None,
    };
    let (disk, seen) = memo.settled.get(&path_key(&place))?;
    (disk.entry_id() == Some(file) && seen == row).then_some(place)
}

/// The placeholder pass makes nothing at `places` until the scan handled them. Not where the delete was told already: the
/// scan drops that one, and what comes back there need not wait.
fn hold_deleted(places: &HashMap<u64, PathBuf>) {
    let waiting = places.values().filter(|path| !delete_was_told(path));
    local_folders::hold_deletes(waiting.map(|path| suppression::key(path)).collect());
}

/// 0.9.5: the change journal says that the files `gone` were deleted, or went to the Recycle Bin. One whose event never
/// came is handled as if it had, but only when it is certain which item that was and that it is gone:
///
/// - the row at its place is as the last pass saw it with this very file there, and it was not seen at two places
///   at once (a hard link);
/// - nothing is at that place now, and the folder it was in is there;
/// - its entry named the item, or it was an ordinary file and one item alone, with its content here, has that place;
/// - no event told of a delete there, and the engine removed nothing there.
///
/// Every other one is dropped: when it was an item all the same, that comes back.
fn handle_deleted(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    memo: &ScanMemo,
    gone: &std::collections::BTreeSet<u64>,
) {
    let places = last_places(bridge, sync_root, memo, gone);
    hold_deleted(&places);
    for (file, path) in &places {
        // The place counted, so this is the row stamp its entry was asked with too.
        let Some((_, seen)) = memo.settled.get(&path_key(path)) else { continue };
        let Some(rel) = crate::engine_bridge::relative_db_path(sync_root, path) else { continue };
        if row_stamp_at(bridge.db(), &rel) != Some(*seen) || !left_its_folder(sync_root, path) {
            continue;
        }
        let item = memo.entries.id_of(*file);
        if item.is_none() && !one_item_with_content_at(bridge, &rel) {
            continue;
        }
        let _one = one_delete_at_a_time();
        // Last: an event that came meanwhile, or a remove by the engine that made the place empty, was told before this.
        if !claim_delete(path) {
            continue;
        }
        bridge.trash_hold.delete_arrived();
        handle_delete_with(bridge, sync_root, path, item.as_deref(), ProtectionCheck::Check);
    }
    local_folders::hold_deletes(Default::default());
}

/// Whether nothing is at `path` for certain.
fn is_gone(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Whether nothing is at `path` for certain, while the folder it was in and the sync folder are there.
fn left_its_folder(sync_root: &std::path::Path, path: &std::path::Path) -> bool {
    is_gone(path) && path.parent().is_some_and(|folder| folder.is_dir()) && sync_root.is_dir()
}

/// Whether one item alone, a file whose content is on this PC, has its place at `rel`.
fn one_item_with_content_at(bridge: &EngineBridge, rel: &str) -> bool {
    use crate::state_db::FileStatus;
    bridge.db().file_rows_at_disk(rel).is_ok_and(|rows| {
        matches!(rows.as_slice(), [row] if !row.is_dir()
            && !matches!(row.status, FileStatus::Trashing | FileStatus::CloudOnly))
    })
}

/// The enabled backup folders differ from the ones the last pass saw (one config read, outside the sync root).
fn backup_keys_changed(bridge: &EngineBridge, memo: &ScanMemo) -> bool {
    let now: Option<std::collections::HashSet<String>> = crate::config::DesktopConfig::load_for(bridge.identity)
        .ok()
        .map(|cfg| cfg.backup_keys_of(bridge.db()).into_iter().collect());
    now != memo.backup_keys
}

/// dc-166: visit each of `paths` (sorted, so a folder comes before what is in it): a folder is
/// scaffolded and walked, a file handed to `on_file`; a path gone, outside the root or engine-internal
/// is passed over (deletes ride the Cloud Files callbacks). RC2-1: the sync root itself named means
/// "something in its top level" (a journal record with no name whose file is gone): its top-level files
/// are handed over from one listing, and no folder is walked for it. `on_unread`: something is at
/// the path, and what it is could not be read now.
pub(super) fn visit_paths(
    sync_root: &std::path::Path,
    paths: &std::collections::BTreeSet<PathBuf>,
    on_dir: &mut dyn FnMut(&std::path::Path, &DiskStamp),
    on_file: &mut dyn FnMut(&std::path::Path, &DiskStamp),
    on_unread: &mut dyn FnMut(&std::path::Path),
) {
    let mut walked: Option<&std::path::Path> = None;
    let mut top_level_listed = false;
    for path in paths {
        if walked.is_some_and(|dir| path.starts_with(dir)) {
            continue;
        }
        let Ok(rel) = path.strip_prefix(sync_root) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            if !top_level_listed {
                top_level_listed = true;
                list_top_level(sync_root, on_file);
            }
            continue;
        }
        if crate::engine_bridge::path_is_engine_internal(sync_root, path) {
            continue;
        }
        if path
            .ancestors()
            .skip(1)
            .take_while(|a| *a != sync_root)
            .any(|a| crate::engine_bridge::path_is_engine_internal(sync_root, a))
        {
            continue;
        }
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) => {
                if is_there_unread(&error) {
                    on_unread(path);
                }
                continue;
            }
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            on_dir(path, &DiskStamp::of(&meta));
            walk_dir(sync_root, path, rel.components().count(), on_dir, on_file);
            walked = Some(path);
        } else if ft.is_file() {
            // The root sorts before everything in it: its listing handed this file over already.
            if top_level_listed && path.parent() == Some(sync_root) {
                continue;
            }
            // Named, so something happened to it: the one place a file is opened for its stamp.
            on_file(path, &DiskStamp::of_path(path, &meta));
        }
    }
}

/// RC2-1: the regular files directly in the sync root, each with its listing's stamp (no file is opened;
/// one the scan found settled and unchanged is skipped by its memo). Folders are left alone: a new or
/// changed one is named by its own journal record.
fn list_top_level(sync_root: &std::path::Path, on_file: &mut dyn FnMut(&std::path::Path, &DiskStamp)) {
    let Ok(entries) = list_dir(sync_root) else {
        tracing::debug!("enumeration scan: top-level listing failed");
        return;
    };
    for entry in entries {
        let path = sync_root.join(&entry.name);
        if entry.kind == ListedKind::File && !crate::engine_bridge::path_is_engine_internal(sync_root, &path) {
            on_file(&path, &entry.stamp);
        }
    }
}

/// Depth-first recursive walk of `dir`, invoking `on_file` for every regular
/// FILE entry with the stamp its folder's listing gave ([`list_dir`]: RC-d, no file is opened
/// here). Skips engine-internal paths (`.beebeeb/`, the lock file) via the
/// shared [`crate::engine_bridge::fs`]'s `path_is_engine_internal` guard, never follows
/// symlinks, and is bounded by [`MAX_SCAN_DEPTH`].
///
/// Errors (an unreadable directory, a racing delete) are logged at trace and
/// skipped — a scan must never abort the whole walk for one bad entry; the next
/// scan retries. `false`: a directory that is there was not listed. It type-checks and unit-tests on every platform (the scan task is
/// only spawned on Windows).
pub(super) fn walk_dir(
    sync_root: &std::path::Path,
    dir: &std::path::Path,
    depth: usize,
    on_dir: &mut dyn FnMut(&std::path::Path, &DiskStamp),
    on_file: &mut dyn FnMut(&std::path::Path, &DiskStamp),
) -> bool {
    if depth > MAX_SCAN_DEPTH {
        tracing::warn!(depth, "enumeration scan hit max depth; not descending further");
        return false;
    }

    // Skip the whole engine-internal subtree up front (`.beebeeb/` etc.) so we
    // never even read its children — cheaper and impossible to misclassify.
    if crate::engine_bridge::path_is_engine_internal(sync_root, dir) {
        tracing::debug!("enumeration scan: skipped engine-internal directory");
        return true;
    }

    let entries = match list_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::debug!(
                error = %e,
                "enumeration scan: listing failed; skipping directory"
            );
            return e.kind() == std::io::ErrorKind::NotFound;
        }
    };

    let mut saw_everything = true;
    for entry in entries {
        let path = dir.join(&entry.name);

        // Engine-internal guard per entry too (the lock file at the root, a
        // nested `.beebeeb`). Cheap and defensive.
        if crate::engine_bridge::path_is_engine_internal(sync_root, &path) {
            tracing::debug!("enumeration scan: skipped engine-internal entry");
            continue;
        }

        // The listing never follows a link, so a symlink is listed as one (we skip it)
        // rather than followed — no symlink-cycle risk, and we never upload through a
        // link to outside the vault.
        match entry.kind {
            ListedKind::Link => tracing::debug!("enumeration scan: skipped symlink"),
            ListedKind::Dir => {
                // PRE-ORDER: ensure this directory's vault folder exists BEFORE we
                // descend, so a nested child resolves its parent (task 0811).
                on_dir(&path, &entry.stamp);
                saw_everything &= walk_dir(sync_root, &path, depth + 1, on_dir, on_file);
            }
            ListedKind::File => on_file(&path, &entry.stamp),
            // Other entry kinds (sockets, devices) are ignored.
            ListedKind::Other => tracing::debug!("enumeration scan: skipped non-file entry"),
        }
    }
    saw_everything
}

/// RE-e (11-24: 12 POST /files/folder on prod right after the first load): whether the folder at `path`, as its
/// parent's listing (or, for a path the change journal named, its own metadata) shows it in `stamp`, is a Cloud Files
/// placeholder. Only the engine mints one, from a server row; a folder made on this PC is a plain folder
/// (`a_folder_made_on_this_pc_gets_no_cloud_files_identity`), and a link is listed as one and never reaches here.
/// The listing's reparse-point bit says so without an open; a folder placeholder can list without it (the Windows
/// test showed one), so a folder without it is asked through one attribute-only open. The caller asks a
/// folder with a row at its path once a run (`ScanMemo::folders`), so an idle synced tree is never opened for this.
pub(super) fn is_placeholder_dir(path: &std::path::Path, stamp: &DiskStamp) -> bool {
    #[cfg(test)]
    if placeholder_dirs_for_tests::marked(path) {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        const REPARSE_POINT: u32 = 0x400;
        stamp.attributes & REPARSE_POINT != 0 || placeholder_at(path)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (path, stamp);
        false
    }
}

/// Tests off Windows, where no folder is a placeholder: the folders a test marks as minted from a server row. Per
/// thread: a scan pass runs on the test's own thread.
#[cfg(test)]
pub(crate) mod placeholder_dirs_for_tests {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    thread_local! {
        static MARKED: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
    }

    /// Mark `path` as a placeholder folder for this thread's scans.
    pub(crate) fn mark(path: &Path) {
        MARKED.with(|m| m.borrow_mut().insert(path.to_path_buf()));
    }

    pub(super) fn marked(path: &Path) -> bool {
        MARKED.with(|m| m.borrow().contains(path))
    }
}

/// Whether the entry at `path` (a folder) is a Cloud Files placeholder, through a handle opened for its attributes
/// only, on the entry itself (never a recall), sharing every access. Not opened: not one.
#[cfg(target_os = "windows")]
fn placeholder_at(path: &std::path::Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
        .is_ok_and(|folder| crate::windows_cf::placeholders::handle_identity(&folder).0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Zero-knowledge: the non-test text of the scan, the watcher and the classifier logs no path or name.
    #[test]
    fn scan_and_classify_logs_carry_no_paths() {
        for (name, src) in [
            ("watcher.rs", include_str!("../watcher.rs")),
            ("watcher/scan.rs", include_str!("scan.rs")),
            (
                "engine_bridge/local_classify.rs",
                include_str!("../engine_bridge/local_classify.rs"),
            ),
        ] {
            let production = src.split("#[cfg(test)]").next().unwrap();
            for (n, line) in production.lines().enumerate() {
                let t = line.trim();
                if t.starts_with("//") {
                    continue;
                }
                for bad in [
                    "path = %",
                    "path = ?",
                    "path=%",
                    "filename = %",
                    "dir.display()",
                    "path.display()",
                ] {
                    assert!(!t.contains(bad), "{name}:{}: log carries a path: {t}", n + 1);
                }
            }
        }
    }

    /// RC-d: the walk decides "unchanged" from the folder's listing and never opens a file for it; only a
    /// path named outside a listing is opened. Pinned in the source, as an open cannot be counted here.
    #[test]
    fn the_walk_opens_no_file_for_its_stamp() {
        let source = include_str!("scan.rs").replace("\r\n", "\n");
        let production = source.split("#[cfg(test)]").next().unwrap();
        let walk = crate::source_pin::body_between(production, "pub(super) fn walk_dir(", "\n}\n");
        for opens in ["of_path(", "identity_at(", "metadata(", "OpenOptions", "File::open"] {
            assert!(!walk.contains(opens), "the walk must not call {opens}");
        }
        assert!(walk.contains("list_dir(dir)") && walk.contains("on_file(&path, &entry.stamp)"));
        let on_file = include_str!("../watcher.rs").replace("\r\n", "\n");
        let on_file = crate::source_pin::body_between(&on_file, "let mut on_file = |", "// Throttle (task 0811)");
        for opens in ["of_path(", "metadata(", "OpenOptions", "File::open"] {
            assert!(!on_file.contains(opens), "the skip decision must not call {opens}");
        }
        assert_eq!(
            production.matches("identity_at(path)").count(),
            1,
            "one caller: of_path"
        );
        assert_eq!(
            production.matches("DiskStamp::of_path(").count(),
            1,
            "one caller: a named path"
        );
    }

    fn listed_stamps(dir: &std::path::Path) -> HashMap<String, (ListedKind, DiskStamp)> {
        list_dir(dir)
            .unwrap()
            .into_iter()
            .map(|e| (e.name.to_string_lossy().into_owned(), (e.kind, e.stamp)))
            .collect()
    }

    /// Where the platform supplies an identity, a stamp without one is never unchanged; elsewhere equal
    /// stamps are.
    #[test]
    fn a_stamp_without_identity_is_never_unchanged_where_there_is_one() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.bin");
        std::fs::write(&f, b"one").unwrap();
        let bare = DiskStamp::of(&std::fs::metadata(&f).unwrap());
        let full = DiskStamp {
            identity: Some((7, 8)),
            ..bare
        };
        assert!(full.unchanged_on(&full, true));
        assert!(!bare.unchanged_on(&bare, true), "no identity on an identity platform");
        assert!(bare.unchanged_on(&bare, false));
        let other_time = DiskStamp {
            identity: Some((9, 8)),
            ..bare
        };
        let other_file = DiskStamp {
            identity: Some((7, 9)),
            ..bare
        };
        assert!(!other_time.unchanged_on(&full, true), "another ChangeTime");
        assert!(!other_file.unchanged_on(&full, true), "another file at the name");
    }

    /// The listing's stamp of a file left alone is the same on the next listing, and what the platform
    /// asks of a stamp (an identity on Windows) the listing supplies: such a file is skipped unopened.
    #[test]
    fn a_listed_file_left_alone_is_unchanged_on_the_next_listing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("a.bin"), b"one").unwrap();
        std::fs::write(dir.path().join("b.bin"), b"three").unwrap();
        let first = listed_stamps(dir.path());
        let second = listed_stamps(dir.path());
        assert_eq!(first.len(), 3);
        assert_eq!(first["sub"].0, ListedKind::Dir);
        for name in ["a.bin", "b.bin"] {
            assert_eq!(first[name].0, ListedKind::File);
            assert!(second[name].1.unchanged_since(&first[name].1), "{name}");
        }
        assert!(!first["a.bin"].1.unchanged_since(&first["b.bin"].1));
        // A change of the bytes is another stamp.
        std::fs::write(dir.path().join("a.bin"), b"longer bytes").unwrap();
        assert!(!listed_stamps(dir.path())["a.bin"].1.unchanged_since(&first["a.bin"].1));
    }

    /// RC-d on Windows: the raw listing says what `std` says of every entry (name, kind, size, time,
    /// attributes) over more than one buffer of entries, and its identity is the one a handle reads.
    #[cfg(target_os = "windows")]
    #[test]
    fn the_windows_listing_agrees_with_std_and_with_a_handle() {
        use std::os::windows::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("Père's Mac mini")).unwrap();
        std::fs::write(root.join("ünïcødé 写真.jpg"), b"picture").unwrap();
        std::fs::write(root.join("empty.txt"), b"").unwrap();
        // 1,500 long names: well over one 64 KB buffer.
        for n in 0..1500 {
            let name = format!("{n:04}-{}.bin", "a-long-name-to-fill-the-listing-buffer".repeat(3));
            std::fs::write(root.join(name), vec![b'x'; n % 7]).unwrap();
        }
        std::os::windows::fs::symlink_dir(root.join("Père's Mac mini"), root.join("junction-like")).ok();
        let listed = listed_stamps(root);
        let mut by_std = 0;
        for entry in std::fs::read_dir(root).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = entry.metadata().unwrap();
            let (kind, stamp) = listed.get(&name).unwrap_or_else(|| panic!("{name} is not listed"));
            let ft = meta.file_type();
            let want = if ft.is_symlink() {
                ListedKind::Link
            } else if ft.is_dir() {
                ListedKind::Dir
            } else {
                ListedKind::File
            };
            assert_eq!(*kind, want, "{name}");
            assert_eq!(stamp.attributes, meta.file_attributes(), "{name}");
            if want == ListedKind::File {
                assert_eq!(stamp.len, meta.len(), "{name}");
                assert_eq!(stamp.modified, meta.modified().ok(), "{name}");
                assert_eq!(stamp.identity, identity_at(&entry.path()), "{name}");
                // A named path's stamp is the listing's: a file the journal names and nothing changed is skipped.
                let named = DiskStamp::of_path(&entry.path(), &std::fs::symlink_metadata(entry.path()).unwrap());
                assert!(named.unchanged_since(stamp), "{name}");
            }
            by_std += 1;
        }
        assert_eq!(listed.len(), by_std, "no entry more, none less (no `.` or `..`)");
        assert!(by_std >= 1503);
    }

    /// Task 2241 on Windows, from the listing alone: a replacement that keeps size and modification time,
    /// and an equal-length rewrite with the time set back, are each another stamp on the next listing.
    #[cfg(target_os = "windows")]
    #[test]
    fn the_windows_listing_shows_what_size_and_time_hide() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let f = root.join("a.bin");
        std::fs::write(&f, b"first bytes").unwrap();
        let time = std::fs::metadata(&f).unwrap().modified().unwrap();
        let before = listed_stamps(root)["a.bin"].1;

        // Equal-length rewrite, modification time set back.
        std::thread::sleep(Duration::from_millis(30));
        let file = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
        std::io::Write::write_all(&mut &file, b"other bytes").unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        let rewritten = listed_stamps(root)["a.bin"].1;
        assert_eq!((rewritten.len, rewritten.modified), (before.len, before.modified));
        assert!(!rewritten.unchanged_since(&before), "the rewrite shows in ChangeTime");

        // Another file with the same size and time renamed over it.
        let other = root.join("b.bin");
        std::fs::write(&other, b"third bytes").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&other).unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        std::fs::rename(&other, &f).unwrap();
        let replaced = listed_stamps(root)["a.bin"].1;
        assert_eq!((replaced.len, replaced.modified), (before.len, before.modified));
        assert_ne!(
            replaced.identity.unwrap().1,
            rewritten.identity.unwrap().1,
            "another file id"
        );
        assert!(!replaced.unchanged_since(&rewritten));
    }

    /// RC-d red test (Windows; elsewhere it held): with no change feed every pass is a walk. 113 opened
    /// each unchanged file on every one of them and classified all of them a second time on the second
    /// (their stamps had no identity yet). Now the second walk skips them all, from the listing.
    #[test]
    fn the_second_walk_skips_every_unchanged_file() {
        use crate::state_db::{FileEntry, FileStatus, ItemKind, StateDb};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sync-root");
        let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        db.set_sync_cursor(1).unwrap();
        for d in 0..3 {
            std::fs::create_dir_all(root.join(format!("d{d}"))).unwrap();
            for f in 0..4 {
                std::fs::write(root.join(format!("d{d}/f{f}.bin")), [b'x'; 64]).unwrap();
                db.upsert_file(&FileEntry {
                    file_id: format!("00000000-0000-4000-8000-{:012}", d * 100 + f),
                    path: format!("d{d}/f{f}.bin"),
                    status: FileStatus::CloudOnly,
                    size_bytes: 64,
                    modified_at: 0,
                    content_hash: None,
                    remote_updated_at: 0,
                    parent_id: None,
                    item_kind: ItemKind::File,
                })
                .unwrap();
            }
        }
        let api = Arc::new(crate::api_client::ApiClient::new(
            "https://api.beebeeb.io".into(),
            "token".into(),
            [17u8; 32],
        ));
        let bridge = EngineBridge::new(&crate::identity::TEST, db.clone(), api);
        let mut memo = ScanMemo::default();
        scan_tick(&bridge, &root, &mut memo, &mut crate::watcher::NoFeed);
        assert_eq!(
            (memo.classified, memo.skipped),
            (12, 0),
            "the first walk classifies each file"
        );
        for pass in 2..=3 {
            scan_tick(&bridge, &root, &mut memo, &mut crate::watcher::NoFeed);
            assert_eq!((memo.classified, memo.skipped), (0, 12), "walk {pass}");
        }
        // A changed file is the only one classified.
        std::fs::write(root.join("d1/f2.bin"), [b'y'; 65]).unwrap();
        scan_tick(&bridge, &root, &mut memo, &mut crate::watcher::NoFeed);
        assert_eq!((memo.classified, memo.skipped), (1, 11));
        // A named path whose file did not change is skipped too (its stamp is the listing's).
        let named: std::collections::BTreeSet<PathBuf> = [root.join("d0/f0.bin")].into();
        let mut feed_named = Named(Some(crate::watcher::Changes::Paths(named)));
        scan_tick(&bridge, &root, &mut memo, &mut feed_named);
        assert_eq!((memo.visited, memo.classified, memo.skipped), (1, 0, 1));
    }

    /// A feed that names what the test told it, once.
    struct Named(Option<crate::watcher::Changes>);

    impl crate::watcher::ChangeFeed for Named {
        fn take(&mut self) -> crate::watcher::Changes {
            self.0.take().unwrap_or(crate::watcher::Changes::Nothing)
        }
    }

    /// RC-d measure, by hand on Windows (a number, not a check):
    /// `cargo test --locked --lib rc_d_measure -- --ignored --nocapture --test-threads 1`.
    /// The process's file operations per scan pass over a tenth of the 41,510-item account (4,110
    /// online-only files in 274 folders, rows in the state DB), with the change journal and without.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "a measurement: prints file operations per pass"]
    fn rc_d_measure_file_operations_per_pass() {
        use crate::state_db::{FileEntry, FileStatus, ItemKind, StateDb};
        const DIRS: usize = 274;
        const PER_DIR: usize = 15;
        fn io_ops() -> [u64; 3] {
            use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS};
            let mut c = IO_COUNTERS::default();
            // SAFETY: `c` is the struct the call fills; the pseudo handle of this process needs no close.
            unsafe { GetProcessIoCounters(GetCurrentProcess(), &mut c).unwrap() };
            [c.ReadOperationCount, c.WriteOperationCount, c.OtherOperationCount]
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sync-root");
        let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        db.set_sync_cursor(1).unwrap();
        for d in 0..DIRS {
            let dir = root.join(format!("d{d:04}"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..PER_DIR {
                std::fs::write(dir.join(format!("f{f:02}.bin")), [b'x'; 64]).unwrap();
                db.upsert_file(&FileEntry {
                    file_id: format!("00000000-0000-4000-8000-{:012}", d * 100 + f),
                    path: format!("d{d:04}/f{f:02}.bin"),
                    status: FileStatus::CloudOnly,
                    size_bytes: 64,
                    modified_at: 0,
                    content_hash: None,
                    remote_updated_at: 0,
                    parent_id: None,
                    item_kind: ItemKind::File,
                })
                .unwrap();
            }
        }
        let api = Arc::new(crate::api_client::ApiClient::new(
            "https://api.beebeeb.io".into(),
            "token".into(),
            [17u8; 32],
        ));
        let bridge = EngineBridge::new(&crate::identity::TEST, db.clone(), api);
        let files = (DIRS * PER_DIR) as f64;
        let pass = |what: &str, memo: &mut ScanMemo, feed: &mut dyn crate::watcher::ChangeFeed| {
            let (before, at) = (io_ops(), Instant::now());
            scan_tick(&bridge, &root, memo, feed);
            let after = io_ops();
            let [r, w, o] = [0, 1, 2].map(|i| after[i] - before[i]);
            println!(
                "RC-d {what}: read {r} write {w} other {o} = {:.2} a file | visited {} classified {} skipped {} | {} ms",
                (r + w + o) as f64 / files,
                memo.visited,
                memo.classified,
                memo.skipped,
                at.elapsed().as_millis()
            );
        };
        // The tip: the change journal (a tick that visits 0 shows it is followed).
        let mut memo = ScanMemo::default();
        let mut feed = crate::watcher::change_feed::open(&root);
        pass("journal, first walk (folders scaffolded)", &mut memo, feed.as_mut());
        for n in 1..=3 {
            pass(&format!("journal, idle tick {n}"), &mut memo, feed.as_mut());
        }
        memo.age_by(FULL_RECHECK_INTERVAL);
        pass("journal, hourly backstop walk", &mut memo, feed.as_mut());
        pass("journal, idle tick after it", &mut memo, feed.as_mut());
        memo.age_by(FULL_RECHECK_INTERVAL);
        pass("journal, second backstop walk", &mut memo, feed.as_mut());
        // No journal (build c54280089, or a volume without one): every pass walks.
        let mut memo = ScanMemo::default();
        for n in 1..=4 {
            pass(&format!("no journal, walk {n}"), &mut memo, &mut crate::watcher::NoFeed);
        }
        memo.age_by(FULL_RECHECK_INTERVAL);
        pass("no journal, hourly walk", &mut memo, &mut crate::watcher::NoFeed);
        pass("no journal, walk after it", &mut memo, &mut crate::watcher::NoFeed);
    }
}
