//! The guard of every fetch that fills a placeholder whole (`callbacks.rs`, `own_save::serve`): a placeholder that
//! holds bytes is looked at before anything is written into it, and while it is being filled.
//!
//! What it holds is read through a handle that reads no data (`FILE_READ_ATTRIBUTES`), opened on the very file the
//! callback names (its file id), so nothing is fetched and no program is kept out.
//! 1. A change on disk (modified data, or not in sync) and no download of the file running here: the fetch fails, the
//!    bytes stay, and the change is held (`engine_bridge::partly_edited::hold`). A change made WHILE a download runs
//!    (its bytes are of the version being served) does not stop it: only what is missing is still sent.
//!    Not in sync is no change when only the engine marked the file so and nobody wrote into it
//!    ([`marked_by_the_engine`]): its bytes are part of a version nobody can name, so 2 applies.
//! 2. Bytes of another version than the one served, or of one nobody can name: the fetch fails and the row is marked
//!    for the stale-ranges pass, which empties the placeholder (it refuses one that holds a change). The next open
//!    fetches the version the server has.
//! 3. A placeholder that holds nothing takes the served version as its identity before its first byte.
//! 4. Before each transfer: still the same size and the same version, and ranges that are on disk are left alone.
//!    Only the range the reader waits for is sent in full, while the file is unchanged: the platform asked for it
//!    because it is not on disk.
//!
//! Must not: log a name or a path; empty, resize or mark a placeholder.

use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::sync::Mutex;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::CloudFilters::*;
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdType, OpenFileById,
};

use super::callbacks::{TRANSFER_CHUNK, transfer_one};
use crate::engine_bridge::{BytesOnDisk, EngineBridge, FillRefused, ServedVersion, bytes_on_disk, gaps, hold};
use crate::state_db::{STALE_RANGES, StateDb};

/// What a placeholder holds, read through a handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Holds {
    on_disk: i64,
    modified: i64,
    in_sync: bool,
    size: i64,
    /// The file's last write, for the held edit's fingerprint and [`Holds::unwritten`].
    written: u64,
    created: u64,
    /// The file's id on its volume, as the callback names it.
    file_index: i64,
}

impl Holds {
    fn nothing(&self) -> bool {
        self.on_disk == 0 && self.modified == 0
    }

    fn whole(&self) -> bool {
        self.on_disk >= self.size
    }

    /// Bytes no fetch put there, or bytes marked as not the server's.
    fn edited(&self) -> bool {
        !self.nothing() && (self.modified > 0 || !self.in_sync)
    }

    /// Whether the file's times say that nobody wrote into this partly downloaded file. A whole second alone says
    /// nothing: archivers, copy tools and other drives leave one too. One of these is enough:
    /// - Its last write is the moment it was made. The engine makes a placeholder with one time for both, and no fetch,
    ///   mark, pin or freeing moves either; a write moves the last one.
    /// - Its last write is the time of the row's version, which the engine gives a placeholder it empties.
    /// - The person asked for the file again (`StateDb::ask_for_it_again`), and nothing was written since: whatever was
    ///   written before that is given up.
    /// - It was made on this PC (so its creation has a fraction) and was last written before the account had it. Only
    ///   part of it is here, so it was freed since, and what came back is the account's.
    fn unwritten(&self, db: &StateDb, file_id: &str) -> bool {
        const SECOND: u64 = 10_000_000;
        let ticks = |at: i64| super::placeholders::unix_to_filetime(at) as u64;
        if self.written == 0 {
            return false;
        }
        self.written == self.created
            || matches!(db.get_file(file_id), Ok(Some(row)) if ticks(row.modified_at) == self.written)
            || matches!(db.asked_again_at(file_id), Ok(Some(at)) if at == self.written)
            || (!self.created.is_multiple_of(SECOND)
                && matches!(db.server_created_at(file_id), Ok(Some(at)) if ticks(at) > self.written))
    }

    /// See [`marked_by_the_engine`].
    fn marked_by_the_engine(&self, db: &StateDb, file_id: &str) -> bool {
        !self.nothing()
            && !self.whole()
            && !self.in_sync
            && self.modified == 0
            && self.unwritten(db, file_id)
            && matches!(db.place_write(file_id), Ok(None))
    }

    /// The bytes are only marked by the engine, and are now to be emptied: the row says so and no change is held for
    /// them. `false`: they are, or may be, a change.
    fn given_up(&self, db: &StateDb, file_id: &str) -> bool {
        if !self.marked_by_the_engine(db, file_id) {
            return false;
        }
        match db.mark_unwritten_ranges_stale(file_id) {
            Ok(Some(new)) => {
                if new {
                    tracing::info!(file_id = %file_id, "only the engine marked the bytes on disk as changed; they are emptied before the next fetch");
                }
                true
            }
            Ok(None) => false,
            Err(e) => {
                tracing::warn!(file_id = %file_id, error = %e, "the bytes on disk could not be marked as another version's");
                false
            }
        }
    }

    /// The change is held. Not one in a file that is whole by now: that one is compared and sent as any other.
    fn hold(&self, db: &StateDb, file_id: &str) {
        if self.whole() {
            return;
        }
        let unknown = self.modified == 0 && db.is_unknown_content(file_id).unwrap_or(false);
        hold(db, file_id, &format!("partly {} {} {}", self.size, self.written, self.modified), unknown);
    }
}

/// What `file` holds and the identity it carries. `None`: not a placeholder, or it cannot be read.
fn read(file: &std::fs::File) -> Option<(Holds, Vec<u8>)> {
    let mut buffer = vec![0u64; 1024];
    // SAFETY: `file` is open for the call; the buffer is 8-byte aligned and its length is passed.
    unsafe {
        CfGetPlaceholderInfo(
            HANDLE(file.as_raw_handle()),
            CF_PLACEHOLDER_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    }
    .ok()?;
    // SAFETY: a successful CF_PLACEHOLDER_INFO_STANDARD call wrote that struct at the start, and its identity (at
    // most 4 KiB, inside the buffer) right after it.
    let info = unsafe { &*buffer.as_ptr().cast::<CF_PLACEHOLDER_STANDARD_INFO>() };
    let identity = unsafe { std::slice::from_raw_parts(info.FileIdentity.as_ptr(), info.FileIdentityLength as usize) };
    let metadata = file.metadata().ok()?;
    let holds = Holds {
        on_disk: info.OnDiskDataSize,
        modified: info.ModifiedDataSize,
        in_sync: info.InSyncState == CF_IN_SYNC_STATE_IN_SYNC,
        size: i64::try_from(metadata.len()).ok()?,
        written: metadata.last_write_time(),
        created: metadata.creation_time(),
        file_index: info.FileId,
    };
    Some((holds, identity.to_vec()))
}

/// Whether `file`, only partly on disk and not in sync, was marked so by the engine and by nobody's change. The start-up
/// guard marks every file whose content it does not know, so that nothing frees it; a partly downloaded one among them
/// would never open again if the mark counted as a change. All of it has to hold; in doubt it is a change:
/// - No modified data. Windows counts the bytes written since the file was last marked in sync; marking it not in sync,
///   pinning it or setting its times leaves the count as it is. A mark in sync ends it, so this alone is no proof:
/// - its times say that nobody wrote into it ([`Holds::unwritten`]);
/// - no save of this PC's own was placed there.
pub(super) fn marked_by_the_engine(db: &StateDb, file: &std::fs::File, file_id: &str) -> bool {
    read(file).is_some_and(|(holds, _)| holds.marked_by_the_engine(db, file_id))
}

/// The scan's look (`engine_bridge::partly_edited`): a change in the partly downloaded file at `path` is held, and one
/// that only the engine marked is given to the stale-ranges pass. Nothing is fetched and nothing on disk is changed.
pub fn hold_if_edited(db: &StateDb, path: &Path, file_id: &str) {
    let Some((holds, identity)) = super::placeholders::open_for_state(path).ok().and_then(|file| read(&file)) else {
        return;
    };
    if identity == file_id.as_bytes() && holds.edited() && !holds.given_up(db, file_id) {
        holds.hold(db, file_id);
    }
}

/// The person asked for the partly downloaded file at `path` again: from here on what it holds counts as the engine's to
/// empty ([`Holds::unwritten`]), and the stale-ranges pass does. `false`: it is not such a file any more (a program wrote
/// into it, it is whole or empty by now, or it cannot be read), and nothing was written down.
pub fn ask_for_it_again(db: &StateDb, path: &Path, file_id: &str) -> rusqlite::Result<bool> {
    let Some((holds, identity)) = super::placeholders::open_for_state(path).ok().and_then(|file| read(&file)) else {
        return Ok(false);
    };
    if identity != file_id.as_bytes()
        || holds.nothing()
        || holds.whole()
        || holds.in_sync
        || holds.modified != 0
        || holds.written == 0
    {
        return Ok(false);
    }
    db.ask_for_it_again(file_id, holds.written)
}

/// The file `index` on the volume of `root`, opened for its attributes only.
fn open_by_index(root: &Path, index: i64) -> Option<std::fs::File> {
    let volume = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(root)
        .ok()?;
    let id = FILE_ID_DESCRIPTOR {
        dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: index },
    };
    // SAFETY: `volume` and `id` outlive the call.
    let handle = unsafe {
        OpenFileById(
            HANDLE(volume.as_raw_handle()),
            &id,
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            FILE_FLAG_OPEN_REPARSE_POINT,
        )
    }
    .ok()?;
    // SAFETY: `handle` was just opened and is owned by nobody else; the `File` closes it once.
    Some(unsafe { std::fs::File::from_raw_handle(handle.0) })
}

/// One fetch's hold on the placeholder it fills.
pub(super) struct Guard<'a> {
    db: &'a StateDb,
    file_id: &'a str,
    file: std::fs::File,
    /// The size the callback was asked for.
    size: i64,
    /// The version the running download serves, once [`Guard::check`] let it in.
    served: Mutex<Option<ServedVersion>>,
}

impl<'a> Guard<'a> {
    /// The placeholder this callback is about. `None`: it could not be opened, so nothing may be written into it.
    pub(super) fn open(info: &CF_CALLBACK_INFO, bridge: &'a EngineBridge, file_id: &'a str) -> Option<Self> {
        let ours = |file: &std::fs::File| {
            read(file).is_some_and(|(holds, identity)| {
                identity == file_id.as_bytes() && (info.FileId == 0 || holds.file_index == info.FileId)
            })
        };
        let by_path = |path: std::path::PathBuf| super::placeholders::open_for_state(&path).ok().filter(ours);
        let file = super::sync_root()
            .filter(|_| info.FileId != 0)
            .and_then(|root| open_by_index(&root, info.FileId))
            .filter(ours)
            .or_else(|| super::callbacks::notify_full_path(info).and_then(by_path))
            .or_else(|| super::callbacks::db_placeholder_path(bridge, file_id).and_then(by_path))?;
        Some(Self {
            db: bridge.db(),
            file_id,
            file,
            size: info.FileSize,
            served: Mutex::new(None),
        })
    }

    fn read(&self) -> Result<Holds, FillRefused> {
        read(&self.file).map(|(holds, _)| holds).ok_or(FillRefused("unreadable"))
    }

    /// Before a fetch asks anybody for anything. `running`: a download of this file runs here (or just ended), so a
    /// change on disk was made in the bytes it brought.
    pub(super) fn before(&self, running: bool) -> Result<(), FillRefused> {
        let holds = self.read()?;
        if holds.nothing() {
            return Ok(());
        }
        if holds.edited() {
            if running {
                return Ok(());
            }
            return Err(self.refuse_edited(&holds));
        }
        // Marked by an earlier fetch and not emptied yet: no download, whose bytes could not be used.
        match self.db.minted_version(self.file_id) {
            Ok(Some(minted)) if minted == STALE_RANGES => Err(FillRefused("version")),
            Ok(_) => Ok(()),
            Err(_) => Err(FillRefused("row")),
        }
    }

    /// The version the download serves is known, and none of it is transferred yet. `joined`: the download is another
    /// fetch's, whose own look came first; the bytes on disk are that download's.
    pub(super) fn check(&self, served: &ServedVersion, joined: bool) -> Result<(), FillRefused> {
        let holds = self.read()?;
        if holds.nothing() {
            self.db
                .record_filling_version(self.file_id, served.object_version_id.as_deref())
                .map_err(|_| FillRefused("row"))?;
            // A change held here earlier is gone (the placeholder was emptied or made again).
            let _ = self.db.release_unsent_edit(self.file_id);
        } else {
            if holds.edited() && !joined {
                return Err(self.refuse_edited(&holds));
            }
            let filled = self.db.filled_version(self.file_id).map_err(|_| FillRefused("row"))?;
            match bytes_on_disk(&filled, served) {
                BytesOnDisk::Same => {}
                BytesOnDisk::Unknown if joined => {}
                _ => {
                    // A file of unknown content the start-up guard has not marked yet, with a write in it that is not
                    // the engine's: left as it is until the guard has looked at it.
                    let unsure = filled.minted_object_version_id.is_none()
                        && !holds.unwritten(self.db, self.file_id)
                        && self.db.is_unknown_content(self.file_id).unwrap_or(true);
                    if !holds.edited() && !holds.whole() && !joined && !unsure {
                        self.mark_stale();
                    }
                    return Err(FillRefused("version"));
                }
            }
        }
        *self.served.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(served.clone());
        Ok(())
    }

    /// Nothing may be fetched into a file that reads as changed: the change is held, or, when only the engine marked it,
    /// the file is emptied first.
    fn refuse_edited(&self, holds: &Holds) -> FillRefused {
        if holds.given_up(self.db, self.file_id) {
            return FillRefused("version");
        }
        holds.hold(self.db, self.file_id);
        FillRefused("changed")
    }

    fn mark_stale(&self) {
        match self.db.mark_ranges_stale(self.file_id) {
            Ok(()) => {
                tracing::info!(file_id = %self.file_id, "the bytes on disk are of another version; they are emptied before the next fetch")
            }
            Err(e) => {
                tracing::warn!(file_id = %self.file_id, error = %e, "the bytes on disk could not be marked as another version's")
            }
        }
    }

    /// The parts of `[start, end)` that may be written now. `required`: the range the reader waits for.
    fn plan(&self, start: i64, end: i64, required: (i64, i64)) -> Result<Vec<(u64, u64)>, FillRefused> {
        let holds = self.read()?;
        if holds.size != self.size {
            return Err(FillRefused("size"));
        }
        let served = self
            .served
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(|served| served.object_version_id.clone());
        if let Some(served) = &served
            && self
                .db
                .names_another_version(self.file_id, served)
                .map_err(|_| FillRefused("row"))?
        {
            // The row names another version since this download began: what is on disk is of two, or not to be told.
            if !holds.nothing() && !holds.whole() {
                self.mark_stale();
            }
            return Err(FillRefused("version"));
        }
        let (start, end, size) = (start as u64, end as u64, self.size as u64);
        if holds.nothing() {
            return Ok(vec![(start, end - start)]);
        }
        let mut on_disk =
            super::placeholders::on_disk_ranges(&self.file, size).map_err(|_| FillRefused("unreadable"))?;
        let mut parts = Vec::new();
        if !holds.edited() {
            let from = start.max(required.0.max(0) as u64);
            let to = end.min(required.0.saturating_add(required.1).max(0) as u64);
            if from < to {
                parts.push((from, to - from));
                on_disk.push((from, to - from));
            }
        }
        parts.extend(gaps(start, end, size, &on_disk).ok_or(FillRefused("page"))?);
        Ok(parts)
    }
}

/// The transfers of one fetch, each through the guard. `guard` is `None` only in a native test that has no engine.
pub(super) struct Fill<'a> {
    pub guard: Option<&'a Guard<'a>>,
    pub connection_key: CF_CONNECTION_KEY,
    pub transfer_key: i64,
    pub request_key: i64,
    /// The range the reader waits for, `(offset, length)`.
    pub required: (i64, i64),
    pub cancelled: &'a dyn Fn() -> bool,
    /// A part of the required range was on disk already and was not sent: the platform still waits for it, so the
    /// callback ends the request ([`super::callbacks::fail_transfer`]); the reader's next read finds the bytes.
    pub left_out: std::cell::Cell<bool>,
}

impl Fill<'_> {
    /// Send `data`, the file's bytes from `offset` on, step by step; a part already on disk is left out. An error
    /// stops it: what was sent stays, and is of the version served.
    ///
    /// SAFETY: the keys come from a live `CF_CALLBACK_INFO`.
    pub(super) unsafe fn send(&self, data: &[u8], offset: i64) -> anyhow::Result<()> {
        let mut done = 0i64;
        while done < data.len() as i64 {
            if (self.cancelled)() {
                return Err(FillRefused("stopped").into());
            }
            let start = offset + done;
            let end = start + (data.len() as i64 - done).min(TRANSFER_CHUNK);
            let parts = match self.guard {
                Some(guard) => guard.plan(start, end, self.required)?,
                None => vec![(start as u64, (end - start) as u64)],
            };
            let (first, last) = (self.required.0, self.required.0.saturating_add(self.required.1));
            let wanted = (end.min(last) - start.max(first)).max(0);
            let sent: i64 = parts
                .iter()
                .map(|(from, length)| (((from + length) as i64).min(last) - (*from as i64).max(first)).max(0))
                .sum();
            if sent < wanted {
                self.left_out.set(true);
            }
            for (from, length) in parts {
                let piece = &data[(from as i64 - offset) as usize..][..length as usize];
                // SAFETY: the caller's contract; `piece` outlives the call, which copies it.
                unsafe {
                    transfer_one(
                        self.connection_key,
                        self.transfer_key,
                        self.request_key,
                        piece.as_ptr().cast(),
                        from as i64,
                        length as i64,
                        windows::Win32::Foundation::STATUS_SUCCESS,
                    )
                }
                .map_err(|e| anyhow::anyhow!("CfExecute(TRANSFER_DATA) failed: {e}"))?;
            }
            done = end - offset;
        }
        Ok(())
    }

    /// The part of `whole` (the whole file) the reader waits for.
    ///
    /// SAFETY: as [`Self::send`].
    pub(super) unsafe fn send_required(&self, whole: &[u8]) -> anyhow::Result<()> {
        let len = whole.len() as i64;
        let start = self.required.0.clamp(0, len);
        let end = self.required.0.saturating_add(self.required.1).clamp(start, len);
        // SAFETY: the caller's contract.
        unsafe { self.send(&whole[start as usize..end as usize], start) }
    }

    /// The rest of `whole`, after the reader has its range (LD-0110).
    ///
    /// SAFETY: as [`Self::send`].
    pub(super) unsafe fn send_rest(&self, whole: &[u8]) -> anyhow::Result<()> {
        for (offset, length) in super::callbacks::rest_ranges(self.required.0, self.required.1, whole.len() as i64)
            .into_iter()
            .flatten()
        {
            // SAFETY: the caller's contract.
            unsafe { self.send(&whole[offset as usize..(offset + length) as usize], offset) }?;
        }
        Ok(())
    }
}
