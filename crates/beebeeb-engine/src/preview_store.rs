//! The local preview store (dm-154): the pictures Photos shows (server thumbnails at medium and large, stored
//! previews), kept encoded on this PC so Photos does not fetch them again on every scroll.
//!
//! - Sealed by core, never plaintext on disk: every entry is one `beebeeb_core::local_seal` snapshot frame under the
//!   account's key, bound to the file id, exactly as [`crate::thumb_cache`] does. No crypto is written here. An entry
//!   of another account, or moved to another file's name, does not open.
//! - Keyed by file id + slot; the version is authenticated inside the seal. A newer version replaces the entry; an
//!   older one is refused; a lookup at another version answers nothing (stale).
//! - The file name is a hash of the account, the file id and the slot: it says nothing about the picture.
//! - Capped in bytes (a setting of this PC, [`default_cap_bytes`] until chosen): a keep that takes the folder past
//!   the cap evicts the least recently used entries until it fits again, and so does a lowered cap, at once
//!   ([`PreviewStore::set_cap`]). A read touches the entry's modified time.
//! - What a folder holds (bytes, entries) is a running total in memory, read from the disk once (one walk) and kept
//!   by every write: a keep under the cap and a usage read walk nothing. The folder is this process's only.
//! - Wiped at sign-out and account switch ([`wipe_account`]); kept across quit and lock.
//!
//! BLOCKS: the disk. Must not: log a name, an id, a path or a byte.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

use beebeeb_core::kdf::MasterKey;
use beebeeb_core::local_seal::{open_recovery_snapshot, seal_recovery_snapshot, SnapshotMeta};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const FOLDER: &str = "preview-store";
const NEW_SUFFIX: &str = ".new";
const GB: u64 = 1024 * 1024 * 1024;
/// The smallest cap a person can choose.
pub const MIN_CAP_BYTES: u64 = GB;
/// The most the default takes.
pub const DEFAULT_CAP_CEILING_BYTES: u64 = 20 * GB;
/// The largest picture one entry holds.
pub const MAX_PICTURE_BYTES: usize = 64 * 1024 * 1024;
/// The plaintext inside the seal:
/// `MAGIC || slot(1) || format(1) || px(4) || has_server_bytes(1) || server_bytes(8) || content_version(8) || bytes`.
/// An entry of `BPS1` has no content version.
const MAGIC: &[u8; 4] = b"BPS2";
const HEAD: usize = 27;
const MAGIC_1: &[u8; 4] = b"BPS1";
const HEAD_1: usize = 19;
/// The snapshot kind the seal records (core knows document kinds only; this store is told apart by its magic and folder).
const SEAL_KIND: u8 = 1;
/// A keep past the cap evicts down to the cap less one part in this many, so a full store walks its folder once per
/// that much kept, not once per keep.
const EVICT_SLACK: u64 = 16;

/// What one store folder holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Total {
    bytes: u64,
    count: u64,
}

type Totals = BTreeMap<PathBuf, Total>;

/// One writer at a time over every store folder (a write and its eviction move together), and under the same lock
/// the running total of each folder: read from the disk the first time it is asked, then kept by every write.
static WRITE: Mutex<Totals> = Mutex::new(BTreeMap::new());

fn write_lock() -> MutexGuard<'static, Totals> {
    WRITE.lock().unwrap_or_else(|p| p.into_inner())
}

/// Which picture of a file an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PictureSlot {
    Medium,
    Large,
    Preview,
}

impl PictureSlot {
    fn code(self) -> u8 {
        match self {
            Self::Medium => 1,
            Self::Large => 2,
            Self::Preview => 3,
        }
    }
}

/// How the bytes of a picture are encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureFormat {
    Webp,
    Jpeg,
    Heic,
    Png,
}

impl PictureFormat {
    fn code(self) -> u8 {
        match self {
            Self::Webp => 1,
            Self::Jpeg => 2,
            Self::Heic => 3,
            Self::Png => 4,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            1 => Self::Webp,
            2 => Self::Jpeg,
            3 => Self::Heic,
            4 => Self::Png,
            _ => return None,
        })
    }
}

/// An encoded picture as the store holds it: the file version it was made from, and its bytes.
pub struct StoredPicture {
    pub version: i64,
    /// The number of the file's version it was made from (`current_version`). 0: not known, matches nothing.
    pub content_version: i64,
    pub slot: PictureSlot,
    pub format: PictureFormat,
    /// The long edge in pixels.
    pub px: u32,
    /// The size the server reported for it, if known (a stored preview is checked against it).
    pub server_bytes: Option<u64>,
    pub bytes: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for StoredPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredPicture")
            .field("version", &self.version)
            .field("content_version", &self.content_version)
            .field("slot", &self.slot)
            .field("format", &self.format)
            .field("px", &self.px)
            .finish_non_exhaustive()
    }
}

/// Why a store call did nothing. Never carries a name or a byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreRefused {
    /// No session, or the session moved on since the call was made.
    NotSignedIn,
    /// Not a picture this keeps (empty, too large, a negative version), or a cap outside its range.
    Refused,
    /// The store holds a newer version of this file's picture already.
    Stale,
    /// The disk, the settings file or the seal refused.
    Failed,
}

/// What the store takes now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreUsage {
    pub bytes: u64,
    pub count: u64,
    pub cap_bytes: u64,
}

/// The cap a PC has until a person chooses one: min(20 GB, total disk / 10).
pub fn default_cap_bytes(total_disk: u64) -> u64 {
    DEFAULT_CAP_CEILING_BYTES.min(total_disk / 10)
}

/// The cap range a person may choose in: 1 GB to half the free space (never below the 1 GB floor).
/// `None` for the free space: it is not known, so no upper bound.
pub fn cap_range(free_disk: Option<u64>) -> (u64, u64) {
    let top = free_disk.map_or(u64::MAX, |free| (free / 2).max(MIN_CAP_BYTES));
    (MIN_CAP_BYTES, top)
}

/// The total and the free bytes of the disk holding `path`, if the system says.
#[cfg(unix)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c` is a valid NUL-terminated path and `stat` is a zeroed out-parameter the call fills.
    let stat = unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut stat) != 0 {
            return None;
        }
        stat
    };
    let unit = stat.f_frsize as u64;
    Some((stat.f_blocks as u64 * unit, stat.f_bavail as u64 * unit))
}

#[cfg(windows)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // Free bytes are the ones available to this user (quotas counted), as statvfs's f_bavail on Unix.
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: `wide` is NUL-terminated and outlives the call; both out-pointers point at live u64s.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), Some(&mut total), None) }.ok()?;
    Some((total, free))
}

#[cfg(not(any(unix, windows)))]
pub fn disk_space(_path: &Path) -> Option<(u64, u64)> {
    None
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn hashed(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    h.update(b"beebeeb-preview-store-name-v1");
    for part in parts {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    hex(&h.finalize())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn account_dir(state_dir: &Path, account_id: &str) -> PathBuf {
    state_dir.join(FOLDER).join(hashed(&["account", account_id]))
}

/// `data` at `path`: a new name, then renamed over the old one. The disk is not asked to flush it: a tile waits for this
/// write, and so does every other keep. An entry that a power cut left short does not open: it is deleted at its next
/// look and fetched again.
fn replace_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut new = path.as_os_str().to_owned();
    new.push(NEW_SUFFIX);
    let new = PathBuf::from(new);
    let written = (|| {
        let mut file = OpenOptions::new().write(true).create(true).truncate(true).open(&new)?;
        file.write_all(data)?;
        // Closed before the rename: Windows renames no file that is open here.
        drop(file);
        fs::rename(&new, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
}

/// One account's store: its folder, its key and its cap.
pub struct PreviewStore<'a> {
    dir: PathBuf,
    account: String,
    master: &'a MasterKey,
    cap_bytes: u64,
}

impl<'a> PreviewStore<'a> {
    pub fn new(state_dir: &Path, account_id: &str, master: &'a MasterKey, cap_bytes: u64) -> Self {
        Self {
            dir: account_dir(state_dir, account_id),
            account: account_id.to_string(),
            master,
            cap_bytes,
        }
    }

    fn entry_path(&self, file_id: &str, slot: PictureSlot) -> PathBuf {
        self.dir
            .join(hashed(&["picture", &self.account, file_id, &slot.code().to_string()]))
    }

    /// The entry of `file_id` in `slot`, opened and checked. `None`: no entry, or one that does not open (another
    /// account's, another file's, damaged); a damaged entry is deleted.
    fn open(&self, file_id: &str, slot: PictureSlot) -> Option<StoredPicture> {
        self.open_under(file_id, slot, None)
    }

    /// [`Self::open`]; `held` is the write lock when the caller holds it already (a damaged entry is deleted under it).
    fn open_under(&self, file_id: &str, slot: PictureSlot, held: Option<&mut Totals>) -> Option<StoredPicture> {
        let path = self.entry_path(file_id, slot);
        let sealed = fs::read(&path).ok()?;
        let opened = open_recovery_snapshot(self.master, file_id, &sealed)
            .ok()
            .and_then(|(meta, plain)| {
                let (head, content_version) = match plain.get(0..4)? {
                    magic if magic == MAGIC => (HEAD, i64::from_be_bytes(plain.get(19..27)?.try_into().ok()?)),
                    magic if magic == MAGIC_1 => (HEAD_1, 0),
                    _ => return None,
                };
                if plain.len() <= head || plain[4] != slot.code() {
                    return None;
                }
                let format = PictureFormat::from_code(plain[5])?;
                let px = u32::from_be_bytes(plain[6..10].try_into().ok()?);
                let server_bytes = match plain[10] {
                    0 => None,
                    1 => Some(u64::from_be_bytes(plain[11..19].try_into().ok()?)),
                    _ => return None,
                };
                Some(StoredPicture {
                    version: meta.base_version,
                    content_version,
                    slot,
                    format,
                    px,
                    server_bytes,
                    bytes: Zeroizing::new(plain[head..].to_vec()),
                })
            });
        let Some(picture) = opened else {
            match held {
                Some(totals) => self.delete_entry(totals, &path),
                None => self.delete_entry(&mut write_lock(), &path),
            }
            return None;
        };
        // Least recently used: a read counts as a use.
        if let Ok(file) = OpenOptions::new().write(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
        Some(picture)
    }

    /// Delete the entry at `path` and take it off the folder's total. Called under [`WRITE`] (`totals` is its guard).
    fn delete_entry(&self, totals: &mut Totals, path: &Path) {
        let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if fs::remove_file(path).is_ok()
            && let Some(total) = totals.get_mut(&self.dir)
        {
            total.bytes = total.bytes.saturating_sub(len);
            total.count = total.count.saturating_sub(1);
        }
    }

    /// The folder's running total: from memory, read from the disk (one walk) the first time. Called under [`WRITE`].
    fn total<'t>(&self, totals: &'t mut Totals) -> &'t mut Total {
        totals
            .entry(self.dir.clone())
            .or_insert_with(|| self.evict_to(u64::MAX, None).unwrap_or_default())
    }

    /// Whether an entry is kept for `file_id` in `slot`: its file is there. Nothing is read, opened or touched, so
    /// the answer says nothing about the entry's version or whether it opens, and the LRU order stays as it was.
    pub fn has(&self, file_id: &str, slot: PictureSlot) -> bool {
        self.entry_path(file_id, slot).is_file()
    }

    /// The newest picture kept for `file_id` in `slot`, whatever its version.
    pub fn get(&self, file_id: &str, slot: PictureSlot) -> Option<StoredPicture> {
        self.open(file_id, slot)
    }

    /// The picture of the content `content_version`, under whatever name and in whatever place; where the row or the
    /// entry has no number, the one made from `version`. Any other entry is stale: nothing.
    pub fn get_at(
        &self,
        file_id: &str,
        slot: PictureSlot,
        version: i64,
        content_version: i64,
    ) -> Option<StoredPicture> {
        self.open(file_id, slot).filter(|p| {
            if content_version > 0 && p.content_version > 0 {
                p.content_version == content_version
            } else {
                p.version == version
            }
        })
    }

    /// WRITES (the disk): keep `picture` for `file_id`, replacing an older version's. Only a keep that takes the folder
    /// past the cap walks it, to evict the least recently used entries; the picture just kept stays.
    pub fn put(&self, file_id: &str, picture: &StoredPicture) -> Result<(), StoreRefused> {
        if picture.version < 0
            || picture.content_version < 0
            || picture.bytes.is_empty()
            || picture.bytes.len() > MAX_PICTURE_BYTES
        {
            return Err(StoreRefused::Refused);
        }
        let mut totals = write_lock();
        // The Preview slot has one version basis for no one: the viewer keeps it at `updated_at`, a remake at the
        // contract's `current_version`. Its entry is judged by size and format against the server's list, so a new
        // preview always replaces the old one. The other slots keep newest-version-wins.
        if picture.slot != PictureSlot::Preview
            && self
                .open_under(file_id, picture.slot, Some(&mut *totals))
                .is_some_and(|held| held.version > picture.version)
        {
            return Err(StoreRefused::Stale);
        }
        let mut plain = Zeroizing::new(Vec::with_capacity(HEAD + picture.bytes.len()));
        plain.extend_from_slice(MAGIC);
        plain.push(picture.slot.code());
        plain.push(picture.format.code());
        plain.extend_from_slice(&picture.px.to_be_bytes());
        plain.push(u8::from(picture.server_bytes.is_some()));
        plain.extend_from_slice(&picture.server_bytes.unwrap_or(0).to_be_bytes());
        plain.extend_from_slice(&picture.content_version.to_be_bytes());
        plain.extend_from_slice(&picture.bytes);
        let meta = SnapshotMeta {
            base_version: picture.version,
            saved_at: now(),
            kind: SEAL_KIND,
        };
        let sealed = seal_recovery_snapshot(self.master, file_id, &meta, &plain).map_err(|_| StoreRefused::Failed)?;
        if sealed.len() as u64 > self.cap_bytes {
            return Err(StoreRefused::Refused);
        }
        fs::create_dir_all(&self.dir).map_err(|_| StoreRefused::Failed)?;
        let path = self.entry_path(file_id, picture.slot);
        // Read the folder (if never read) before the write, so the walk and the write do not both count the entry.
        self.total(&mut totals);
        let replaced = fs::metadata(&path).ok().filter(|m| m.is_file()).map(|m| m.len());
        replace_file(&path, &sealed).map_err(|_| StoreRefused::Failed)?;
        let sealed_len = sealed.len() as u64;
        let total = self.total(&mut totals);
        total.bytes = total
            .bytes
            .saturating_sub(replaced.unwrap_or(0))
            .saturating_add(sealed_len);
        total.count += u64::from(replaced.is_none());
        if total.bytes > self.cap_bytes {
            // Past the cap: one walk, down to a little under it (never under the entry just kept).
            let to = (self.cap_bytes - self.cap_bytes / EVICT_SLACK).max(sealed_len);
            if let Some(after) = self.evict_to(to, Some(&path)) {
                *total = after;
            }
        }
        Ok(())
    }

    /// WRITES (the disk): delete the entry of `file_id` in `slot`.
    pub fn remove(&self, file_id: &str, slot: PictureSlot) {
        self.delete_entry(&mut write_lock(), &self.entry_path(file_id, slot));
    }

    /// WRITES (the disk): take `cap_bytes` as the cap and evict at once, least recently used first, until the folder fits.
    pub fn set_cap(&mut self, cap_bytes: u64) -> StoreUsage {
        let mut totals = write_lock();
        self.cap_bytes = cap_bytes;
        let total = self.evict_to(cap_bytes, None).unwrap_or_default();
        totals.insert(self.dir.clone(), total);
        StoreUsage {
            bytes: total.bytes,
            count: total.count,
            cap_bytes,
        }
    }

    /// Delete the least recently used entries until the folder fits `cap`; `keep` (the entry just written) goes last.
    /// Leftover `.new` files of an interrupted write go first. Called under [`WRITE`]. Walks the whole folder; answers
    /// what it holds afterwards (`None`: the folder could not be listed; a folder that is not there holds nothing).
    fn evict_to(&self, cap: u64, keep: Option<&Path>) -> Option<Total> {
        let read = match fs::read_dir(&self.dir) {
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Total::default()),
            Err(_) => return None,
        };
        let mut entries: Vec<(bool, SystemTime, u64, PathBuf)> = Vec::new();
        for entry in read.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == &NEW_SUFFIX[1..]) {
                let _ = fs::remove_file(&path);
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let used = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            entries.push((keep == Some(path.as_path()), used, meta.len(), path));
        }
        let mut total = Total {
            bytes: entries.iter().map(|e| e.2).sum(),
            count: entries.len() as u64,
        };
        if total.bytes <= cap {
            return Some(total);
        }
        // Oldest first; the entry just written sorts after every other.
        entries.sort_by_key(|a| (a.0, a.1));
        for (_, _, len, path) in entries {
            if total.bytes <= cap {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total.bytes = total.bytes.saturating_sub(len);
                total.count -= 1;
            }
        }
        Some(total)
    }

    /// The bytes and entries the store takes on disk now, and its cap: the running total (no walk once it is read).
    pub fn usage(&self) -> StoreUsage {
        let total = *self.total(&mut write_lock());
        StoreUsage {
            bytes: total.bytes,
            count: total.count,
            cap_bytes: self.cap_bytes,
        }
    }
}

/// Delete every entry of the account (and the folder): at sign-out and at account switch. Nothing there is kept.
pub fn wipe_account(state_dir: &Path, account_id: &str) -> std::io::Result<()> {
    let mut totals = write_lock();
    let dir = account_dir(state_dir, account_id);
    // Read again from the disk next time: a wipe that failed half-way leaves what it leaves.
    totals.remove(&dir);
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "preview_store_tests.rs"]
mod preview_store_tests;
