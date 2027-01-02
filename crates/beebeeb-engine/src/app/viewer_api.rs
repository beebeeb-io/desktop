//! An open file, for a host without a UI toolkit (the native viewer window): what the local state says about the
//! file ([`Engine::open_file_facts`]) and its content, downloaded and decrypted IN MEMORY
//! ([`Engine::open_file_in_memory`]).
//!
//! The content comes by the one download path every hydrate uses (`EngineBridge::open_in_memory`, which ends in
//! `hydrate_whole_file_metered`: the same keys, the same version pin, the same per-chunk checks). No crypto of
//! its own. Nothing about the file is recorded and nothing is written to disk: no status, no cache row, no temp
//! file. The bytes are handed over in a [`Zeroizing`] buffer, wiped when the host drops it; a download that is
//! cancelled or outlives its session is dropped (and wiped) here and never handed over.
//!
//! Session rule: the token, the vault key and the session's generation leave the session's lock together; the
//! local state is reached through the account-bound handle (task 2488); the hand-over happens only while the
//! session in memory is still the very one they were copied from ([`Engine::session_is_still`], asked with no
//! session change half done). Every answer carries that generation, for the host to compare.
//!
//! A file whose bytes are wholly on this computer is read from there instead ([`Engine::open_local_copy_in_memory`]):
//! it opens without a connection, and a change made here that is not sent yet is what is shown (never the older
//! version the server holds). That read is bounded, never fetches a file that is not wholly here, and its answer
//! says where the content came from ([`OnThisPc`]).
//!
//! A change made here that is not sent yet may be a save that waits for its upload: its copy is staged in the
//! engine's own place, and neither Finder's copy nor the account's folder holds those bytes. An open of the file
//! reads the staged copy (`viewer_staged.rs`), so the document can be opened again, whether Beebeeb can be reached
//! or not.
//!
//! The handle is the one for changes: resolving the key of a file in a shared folder may record that folder's
//! custody (the engine's own ratchet, as every other download of such a file does), and that is the only thing
//! this module can cause to be written.
//!
//! BLOCKS: [`Engine::open_file_in_memory`] is a worker's (the network); [`Engine::open_file_facts`] reads the
//! local state alone, as a listing does. Must not: log or return a name, a path, a key or a byte of content
//! outside the two answer types; write a decrypted byte anywhere.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use zeroize::Zeroizing;

use super::settings_api::{AccountCallError, kind_of};
use super::{CredentialStores, Engine, LocalStateRefused};
use crate::account::{AccountRuntime, SessionGeneration};
use crate::api_client::{ApiClient, ChunkUnreachable};
use crate::direct_download::DirectError;
use crate::engine_bridge::{EngineBridge, EngineError, InMemoryOpen, error_http_status};
use crate::state_db::FileStatus;

#[cfg(test)]
#[path = "viewer_api_tests.rs"]
mod tests;

// A save of the file that is staged here and waiting for its upload, read for an open (the copy on this computer).
#[path = "viewer_staged.rs"]
mod staged;
use staged::StagedUse;

/// mac-252: the bytes `open_file_in_memory` downloaded, kept in memory only (never written anywhere) so the next open of
/// the same version is served from here while Finder's copy stays dataless. At most [`OPENED_KEEP_FILES`] files and
/// [`OPENED_KEEP_BYTES`] per account, oldest out first; wiped when the session ends ([`wipe_opened_copies`]).
struct OpenedKept {
    /// The account it was opened in: a session's number alone says nothing about another account's.
    of: std::sync::Weak<AccountRuntime>,
    session: SessionGeneration,
    file_id: String,
    version: i64,
    bytes: Zeroizing<Vec<u8>>,
}

static OPENED_KEPT: std::sync::Mutex<Vec<OpenedKept>> = std::sync::Mutex::new(Vec::new());
const OPENED_KEEP_FILES: usize = 4;
const OPENED_KEEP_BYTES: usize = 64 * 1024 * 1024;

fn keep_opened_copy(
    acct: &Arc<AccountRuntime>,
    session: SessionGeneration,
    file_id: &str,
    version: i64,
    bytes: &[u8],
) {
    if version <= 0 || bytes.len() > OPENED_KEEP_BYTES {
        return;
    }
    let Ok(mut held) = OPENED_KEPT.lock() else { return };
    let of = Arc::downgrade(acct);
    // What an account that is gone left goes too.
    held.retain(|k| {
        k.of.strong_count() > 0 && !(k.of.ptr_eq(&of) && k.file_id == file_id && k.session == session)
    });
    held.push(OpenedKept {
        of: of.clone(),
        session,
        file_id: file_id.to_string(),
        version,
        bytes: Zeroizing::new(bytes.to_vec()),
    });
    // This account's oldest out first (dropping wipes the bytes).
    loop {
        let (files, size) = held
            .iter()
            .filter(|k| k.of.ptr_eq(&of))
            .fold((0usize, 0usize), |(files, size), k| (files + 1, size + k.bytes.len()));
        if files <= OPENED_KEEP_FILES && size <= OPENED_KEEP_BYTES {
            break;
        }
        let Some(oldest) = held.iter().position(|k| k.of.ptr_eq(&of)) else { break };
        held.remove(oldest);
    }
}

fn opened_copy(
    acct: &Arc<AccountRuntime>,
    session: SessionGeneration,
    file_id: &str,
    version: i64,
) -> Option<Zeroizing<Vec<u8>>> {
    let of = Arc::downgrade(acct);
    let held = OPENED_KEPT.lock().ok()?;
    held.iter()
        .find(|k| k.of.ptr_eq(&of) && k.session == session && k.file_id == file_id && k.version == version)
        .map(|k| k.bytes.clone())
}

/// The session of `acct` ended (lock, sign-out, account switch): every open kept for it is wiped.
pub(super) fn wipe_opened_copies(acct: &Arc<AccountRuntime>) {
    let of = Arc::downgrade(acct);
    if let Ok(mut held) = OPENED_KEPT.lock() {
        // Only what belongs to another account that is still there stays.
        held.retain(|k| k.of.strong_count() > 0 && !k.of.ptr_eq(&of));
    }
}

/// How often a download under way asks whether it was cancelled or its session ended.
const ASK_EVERY: Duration = Duration::from_millis(50);

/// The client a session's opens, and the parts of a file being played, share: dm-125 keeps it apart from the one the
/// Photos grid and the thumbnails use, and an open or a part right after another one goes over the connections that are
/// there, with the transfer's discovery already asked. Found by the account, the session's generation and the API base.
/// Held weakly here: the strong hold is a keeper on the opens' runtime, which lets it go once the session moves on
/// (every unlock, lock and sign-out moves it) or no file was opened and no part was read for [`OPENS_CLIENT_KEPT`], so
/// the copies of the token and the key in it (wiped as it drops) go then.
struct OpensClient {
    acct: std::sync::Weak<AccountRuntime>,
    session: SessionGeneration,
    api_base: String,
    api: std::sync::Weak<ApiClient>,
    /// By the clock on the wall: a computer that slept does not take up a connection from before.
    used: SystemTime,
}

static OPENS_CLIENT: std::sync::Mutex<Option<OpensClient>> = std::sync::Mutex::new(None);

/// How long after an open its client is kept for the next one.
const OPENS_CLIENT_KEPT: Duration = Duration::from_secs(45);

/// Whether something that happened at `then` is younger than `within` (a clock set back says no).
fn is_recent(then: SystemTime, within: Duration) -> bool {
    then.elapsed().is_ok_and(|age| age < within)
}

/// The still picture `encoded` (JPEG, PNG, GIF, WebP), upright, at HALF its width and height as RGBA: what a window
/// draws of a photo far larger than itself, for a quarter of the memory. Each pixel is the mean of four, in linear
/// light. `None`: it does not decode, a side is over `max_side`, or it has see-through parts. A worker's: it takes as
/// long as the decode.
pub fn picture_at_half(encoded: &[u8], max_side: u32) -> Option<(u32, u32, Zeroizing<Vec<u8>>)> {
    use image::ImageDecoder as _;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(encoded))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
    limits.max_alloc = Some(u64::from(max_side) * u64::from(max_side) * 4);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let turned = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let whole = image::DynamicImage::from_decoder(decoder).ok()?;
    let (width, height) = (whole.width(), whole.height());
    if whole.color().has_alpha() || width < 2 || height < 2 {
        return None;
    }
    let rgb = Zeroizing::new(whole.into_rgb8().into_raw());
    // An 8-bit value as light (0 to 65,535), and the light of four of them back as a value.
    let light: Vec<u32> = (0..256u32)
        .map(|value| {
            let value = value as f32 / 255.0;
            let light = if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            };
            (light * 65_535.0 + 0.5) as u32
        })
        .collect();
    let value: Vec<u8> = (0..4_096u32)
        .map(|light| {
            let light = (light as f32 + 0.5) / 4_096.0;
            let value = if light <= 0.003_130_8 {
                light * 12.92
            } else {
                1.055 * light.powf(1.0 / 2.4) - 0.055
            };
            (value * 255.0 + 0.5) as u8
        })
        .collect();
    let (half_width, half_height) = (width / 2, height / 2);
    let row = width as usize * 3;
    let mut half = Vec::with_capacity(half_width as usize * half_height as usize * 4);
    for two in rgb.chunks_exact(row * 2) {
        let (upper, lower) = two.split_at(row);
        for (above, below) in upper.as_chunks::<6>().0.iter().zip(lower.as_chunks::<6>().0) {
            let mean = |c: usize| {
                let sum = light[above[c] as usize]
                    + light[above[c + 3] as usize]
                    + light[below[c] as usize]
                    + light[below[c + 3] as usize];
                value[(sum >> 6) as usize]
            };
            half.extend_from_slice(&[mean(0), mean(1), mean(2), 255]);
        }
    }
    drop(rgb);
    let mut upright = image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(half_width, half_height, half)?);
    upright.apply_orientation(turned);
    let upright = upright.into_rgba8();
    let (width, height) = upright.dimensions();
    Some((width, height, Zeroizing::new(upright.into_raw())))
}

/// What the local state says about a file, and the session it was read for.
#[derive(Clone, PartialEq, Eq)]
pub struct OpenFileFacts {
    /// A host compares it with [`Engine::session_turn`] and drops facts whose session is gone.
    pub session: SessionGeneration,
    /// The file's name, decrypted (the last part of its path in the account's files).
    pub name: String,
    /// The folders above it, outermost first.
    pub folders: Vec<String>,
    /// Its size in bytes, as last synced.
    pub size: u64,
    /// What the local state says about the file's bytes on this computer. `None`: not here (online only, on
    /// its way down, or in a state that is not a copy to show). What is really on disk is asked again when the
    /// copy is read ([`Engine::open_local_copy_in_memory`]).
    pub on_this_pc: Option<OnThisPc>,
    /// The local state says this computer's copy and Beebeeb's version are not settled with each other (two
    /// versions to choose from, or a sync of this file that failed). Such a copy is not read as the file; a
    /// download shows the version Beebeeb has, and a host says that it may not be what is on this computer.
    pub unsettled_here: bool,
}

/// A file's bytes are on this computer, as the local state has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnThisPc {
    /// The copy here is the version Beebeeb has.
    InSync,
    /// The copy here has a change that is not in Beebeeb yet.
    NotSentYet,
}

fn on_this_pc(status: &FileStatus) -> Option<OnThisPc> {
    match status {
        FileStatus::Local => Some(OnThisPc::InSync),
        FileStatus::Uploading => Some(OnThisPc::NotSentYet),
        // Not a copy to show as the file: not here, half here, two versions to choose from, or on its way out.
        FileStatus::CloudOnly
        | FileStatus::Downloading
        | FileStatus::Conflict
        | FileStatus::Error
        | FileStatus::Trashing => None,
    }
}

fn unsettled_here(status: &FileStatus) -> bool {
    matches!(status, FileStatus::Conflict | FileStatus::Error)
}

/// The session and the size, never the name or a folder: a `{:?}` must not print one.
impl std::fmt::Debug for OpenFileFacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenFileFacts")
            .field("session", &self.session)
            .field("size", &self.size)
            .field("on_this_pc", &self.on_this_pc)
            .field("unsettled_here", &self.unsettled_here)
            .finish_non_exhaustive()
    }
}

/// A file's content, decrypted, and the session it was decrypted for. The bytes are wiped when this is dropped.
pub struct OpenedFile {
    /// A host compares it with [`Engine::session_turn`] and drops content whose session is gone.
    pub session: SessionGeneration,
    pub bytes: Zeroizing<Vec<u8>>,
}

/// How many bytes, never one of them.
impl std::fmt::Debug for OpenedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenedFile")
            .field("session", &self.session)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// A file's content as it is on this computer, and the session it was read for. The bytes are wiped when this
/// is dropped.
pub struct OpenedLocalCopy {
    pub session: SessionGeneration,
    pub bytes: Zeroizing<Vec<u8>>,
    /// Whether this copy is what Beebeeb has, by the local state and the copy's own size.
    pub copy: OnThisPc,
    /// `Some`: the bytes are the staged copy of a save of this file that is waiting for its upload (the newest the
    /// person saved here), read from where the engine keeps it, never from Finder's copy or the account's folder.
    pub staged: Option<StagedSave>,
}

/// How many bytes, never one of them.
impl std::fmt::Debug for OpenedLocalCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenedLocalCopy")
            .field("session", &self.session)
            .field("bytes", &self.bytes.len())
            .field("copy", &self.copy)
            .field("staged", &self.staged)
            .finish()
    }
}

/// The copy that was read is the staged copy of a save waiting for its upload: what a host says of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StagedSave {
    /// The version the save is made over: the version the local state holds.
    pub base: i64,
    /// Unix seconds: when the save was stored on this computer.
    pub saved_at: i64,
    /// As far as this computer knows Beebeeb can be reached, so the upload goes on now. `false`: it waits for the
    /// connection.
    pub uploading: bool,
    /// The file is a new one in a folder somebody else shared: this version does not send it, nor the save.
    pub only_here: bool,
    /// The opening that read it carries the save on: its next save goes after it, and the version the save lands as
    /// is that opening's own ([`super::viewer_edit_api::EditFacts::own`]). `false`: read for no opening, or the save
    /// is held back (parked), and a save after it is refused until it is settled.
    pub continued: bool,
    /// The save was made in this app's own editor. `false`: another program made it, or it is not known (a save an
    /// earlier version of the app queued, a new file's own upload).
    pub own: bool,
}

/// What reading the copy on this computer came to.
#[derive(Debug)]
pub enum LocalCopy {
    /// The whole copy, read into memory.
    Opened(OpenedLocalCopy),
    /// The file's bytes are not wholly on this computer (or cannot be told to be, or no folder is set up for
    /// them): nothing was read and nothing was fetched. The caller downloads the file instead.
    NotHere,
    /// The copy on this computer is of a version older than the one the local state holds now (another device's
    /// version was pulled and these bytes were not replaced), or which version it is is not known: it is never
    /// read as the version Beebeeb has. Nothing was read and nothing was fetched. The caller downloads the file
    /// instead, and says that the copy on this computer is not in sync with it.
    Behind,
}

/// Why a file was not opened. Fixed kinds: none carries a name, an id or a server's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenFileError {
    /// No session in memory (signed out, or locked), or it changed while the call ran: nothing is handed over.
    NotSignedIn,
    /// Beebeeb no longer accepts this session.
    SessionEnded,
    /// The local state on this computer is not provably the signed-in account's: nothing of it is read.
    NotYours,
    /// Nothing has synced on this computer yet: its local state holds no files at all, so it says nothing
    /// about this one (it is not "no such file").
    NothingSynced,
    /// No such file: not in the local state, a folder, or gone from Beebeeb.
    NotFound,
    /// The file is larger than the caller holds in memory, by its stated size or the copy's own length:
    /// `size`. Nothing of it was downloaded or read.
    TooLarge { size: u64 },
    /// The file passed the caller's limit while it was downloaded or read, although its stated size (or the
    /// copy's length when it was asked) was within it. It was given up and what was held was wiped. How large
    /// it is, is not known.
    OverLimit,
    /// This computer holds a change to the file that is not in Beebeeb yet, and the copy could not be read
    /// just now (another program holds it, it is being written, or it is not where the local state says). The
    /// version Beebeeb has is NOT handed over in its place.
    CopyNotReadable,
    /// The caller stopped the download; nothing of it is kept.
    Cancelled,
    /// Beebeeb could not be reached.
    Offline,
    /// Beebeeb refused this account the file (403): it is no longer shared with it, or its access was taken away.
    /// Nothing was downloaded, and nothing changed.
    NoAccess,
    /// The file kept changing while it was downloaded (a newer version came in each time, past the route's own
    /// restarts). Nothing of it is kept; opening it again may work.
    ChangedWhileOpening,
    /// The download or the decryption failed. Nothing changed.
    Failed,
}

impl OpenFileError {
    /// The kind in a word, for a log line.
    // words for the log
    pub fn kind(self) -> &'static str {
        match self {
            Self::NotSignedIn => "not_signed_in",
            Self::SessionEnded => "session_ended",
            Self::NotYours => "not_this_accounts",
            Self::NothingSynced => "nothing_synced",
            Self::NotFound => "not_found",
            Self::TooLarge { .. } => "too_large",
            Self::OverLimit => "over_limit",
            Self::CopyNotReadable => "copy_not_readable",
            Self::Cancelled => "cancelled",
            Self::Offline => "offline",
            Self::NoAccess => "no_access",
            Self::ChangedWhileOpening => "changed_while_opening",
            Self::Failed => "failed",
        }
    }
}

pub(crate) fn refused(refusal: LocalStateRefused) -> OpenFileError {
    match refusal {
        LocalStateRefused::SessionEnded => OpenFileError::SessionEnded,
        LocalStateRefused::NothingSynced => OpenFileError::NothingSynced,
        LocalStateRefused::Unreadable => OpenFileError::Failed,
        refusal if refusal.not_this_accounts() => OpenFileError::NotYours,
        _ => OpenFileError::NotSignedIn,
    }
}

/// The kind of a failed download, read from the error's chain (never its text). Every download route is named
/// here: the metadata request and the unpinned chunk route fail with the API client's own typed errors; the
/// pinned and the direct route with [`DirectError`] (an authorization answer or a not-found, never routed
/// around) or [`ChunkUnreachable`] (no whole answer after the route's own retries).
pub(crate) fn failure(error: EngineError) -> OpenFileError {
    if let Some(direct) = error.caused_by::<DirectError>() {
        return match direct {
            DirectError::Refused(401) => OpenFileError::SessionEnded,
            DirectError::Refused(404) => OpenFileError::NotFound,
            // No longer allowed: said as that, never as a failed decryption.
            DirectError::Refused(403) => OpenFileError::NoAccess,
            DirectError::VersionChanged => OpenFileError::ChangedWhileOpening,
            // Another refusal, a chunk that did not authenticate or could not be kept: the download failed, and
            // nothing changed.
            DirectError::Refused(_) | DirectError::Corrupt | DirectError::NotWritten(_) => OpenFileError::Failed,
        };
    }
    if error.caused_by::<ChunkUnreachable>().is_some() {
        return OpenFileError::Offline;
    }
    let EngineError::Api(error) = error else {
        return OpenFileError::Failed;
    };
    if error_http_status(&error) == Some(404) {
        return OpenFileError::NotFound;
    }
    match kind_of(&error) {
        AccountCallError::SessionEnded => OpenFileError::SessionEnded,
        AccountCallError::Offline => OpenFileError::Offline,
        AccountCallError::NotSignedIn => OpenFileError::NotSignedIn,
        AccountCallError::Unavailable | AccountCallError::ServerError | AccountCallError::Unreadable => {
            OpenFileError::Failed
        }
    }
}

impl<C: CredentialStores> Engine<C> {
    /// What the signed-in account's local state says about the file `file_id`: its name, the folders above it and
    /// its size. Read through the account-bound handle (task 2488): a state that is not the session's answers
    /// nothing. A folder is [`OpenFileError::NotFound`]: only a file opens. No network.
    pub fn open_file_facts(&self, file_id: &str) -> Result<OpenFileFacts, OpenFileError> {
        // First: a session change during the read makes the facts older than the session, never newer.
        let session = self.acct.session_generation();
        let entry = self
            .local_state()
            .map_err(refused)?
            .with(|db| db.get_file(&super::viewer_edit_api::row_id_of(db, file_id)?))
            .map_err(refused)?
            .map_err(|_| OpenFileError::Failed)?
            .ok_or(OpenFileError::NotFound)?;
        if entry.is_dir() {
            return Err(OpenFileError::NotFound);
        }
        let mut parts: Vec<String> = entry
            .path
            .split('/')
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect();
        let name = parts.pop().ok_or(OpenFileError::NotFound)?;
        Ok(OpenFileFacts {
            session,
            name,
            folders: parts,
            size: u64::try_from(entry.size_bytes).unwrap_or(0),
            on_this_pc: on_this_pc(&entry.status),
            unsettled_here: unsettled_here(&entry.status),
        })
    }

    /// The content of the file `file_id` as it is ON THIS COMPUTER, read into memory for the session in memory:
    /// for a file kept here it needs no connection, and a change made here that is not sent yet is what it
    /// answers. No network, and nothing is written.
    ///
    /// [`LocalCopy::NotHere`] unless the local state says the file's bytes are here AND the file in the
    /// account's folder is a plain file whose every byte is on disk (on Windows a file that is not wholly on
    /// disk is never opened: opening it would fetch it; this process's own fetch of it is refused for the
    /// length of the read as well). A name that leads to a different file on this computer is `NotHere` too.
    ///
    /// A copy over `max_bytes` is [`OpenFileError::TooLarge`] from its length alone; the read itself is bounded
    /// too (a file that grows past the limit meanwhile is [`OpenFileError::OverLimit`], never more than
    /// `max_bytes` + 1 in memory). `cancel` and the session are asked between pieces. The hand-over is the same
    /// as a download's: only while the session in memory is still the one the read began for.
    ///
    /// A copy the local state says holds a change that is not sent yet, and that cannot be read now, is
    /// [`OpenFileError::CopyNotReadable`], never `NotHere`: the caller must not show the older version Beebeeb
    /// has as if it were the file.
    ///
    /// Dm-72: on a Mac the copy of a file kept there is Finder's (the File Provider's materialised item; the
    /// engine's own folder holds none since dm-71). It is read by the same rules while it is in sync, and its
    /// length is the synced size; anything else is asked of the engine's own folder as before.
    pub fn open_local_copy_in_memory(
        &self,
        file_id: &str,
        max_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<LocalCopy, OpenFileError> {
        self.open_local_copy(file_id, max_bytes, cancel, true, false, StagedUse::Read)
    }

    /// [`Self::open_local_copy_in_memory`] for the viewer's opening `opening` ([`Self::viewer_opening`]). When the
    /// copy it reads is the staged copy of a save that is waiting for its upload, that opening carries the save on
    /// ([`StagedSave::continued`]): a save of it goes after the staged one and is never refused as an earlier
    /// opening's change, and the version the staged save lands as is its own. No other opening's save is touched.
    pub fn open_local_copy_for_opening(
        &self,
        file_id: &str,
        max_bytes: u64,
        cancel: &AtomicBool,
        opening: u64,
    ) -> Result<LocalCopy, OpenFileError> {
        self.open_local_copy(file_id, max_bytes, cancel, true, false, StagedUse::Continue(opening))
    }

    /// [`Self::open_local_copy_in_memory`] of the copy in the engine's own folder only, never Finder's: for a
    /// caller that goes on to read the file by its place in that folder (the media stream).
    pub(crate) fn open_own_folder_copy_in_memory(
        &self,
        file_id: &str,
        max_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<LocalCopy, OpenFileError> {
        self.open_local_copy(file_id, max_bytes, cancel, false, false, StagedUse::Never)
    }

    /// Dm-231: proves, once, that the copy on this computer is the version `version` whose bytes `server` are
    /// (just downloaded for it). A copy that predates the record of what a hydrate or a landing materialised, or
    /// one whose record was lost, is read here (the engine's own folder's or Finder's) without the "behind"
    /// rule and compared byte for byte: equal, and the row still at `version` and synced, the version and hash
    /// are recorded as the agreed content, so the next open reads it here. Anything else (no copy, other bytes,
    /// the row moved on) records nothing and the server's bytes stay the answer. Never errors: a proof that
    /// could not be made is no proof.
    pub(super) fn prove_local_copy(&self, file_id: &str, version: i64, max_bytes: u64, cancel: &AtomicBool, server: &[u8]) {
        // Dm-234: every way out says which check failed (words and numbers only), and the write says ok or its error.
        let copy = match self.open_local_copy(file_id, max_bytes, cancel, true, true, StagedUse::Never) {
            Ok(LocalCopy::Opened(copy)) => copy,
            Ok(LocalCopy::NotHere) => {
                eprintln!("open proof: not written: no readable local copy (the reason is the line above)");
                return;
            }
            Ok(LocalCopy::Behind) => {
                eprintln!("open proof: not written: copy reported behind while proving (unexpected)");
                return;
            }
            Err(error) => {
                eprintln!("open proof: not written: local copy read failed: {}", error.kind());
                return;
            }
        };
        if version <= 0 {
            eprintln!("open proof: not written: the row held version {version} before the download (no version to prove)");
            return;
        }
        if copy.bytes.as_slice() != server {
            eprintln!(
                "open proof: not written: hash differs (local copy {} bytes, download {} bytes)",
                copy.bytes.len(),
                server.len()
            );
            return;
        }
        let hash = crate::engine_bridge::sha256_hex(server);
        // A write: the handle for changes (the read one refuses it).
        let Ok(state) = self.local_state_for_changes() else {
            eprintln!("open proof: not written: the local state refused a write handle");
            return;
        };
        let done = state.with(|db| {
            // Only while the row still holds that very version and nothing of the file is mid-transfer.
            let status = db.get_file(file_id)?.map(|row| row.status);
            let at = db.get_file_contract_state(file_id)?.map(|c| c.current_version);
            if status != Some(crate::state_db::FileStatus::Local) {
                return Ok::<_, rusqlite::Error>(Err(format!(
                    "the row is not settled (status {})",
                    status.map_or_else(|| "missing".to_string(), |s| format!("{s:?}"))
                )));
            }
            if at != Some(version) {
                return Ok(Err(format!(
                    "the row moved on during the download (version {version} before, {} now)",
                    at.map_or_else(|| "none".to_string(), |v| v.to_string())
                )));
            }
            db.record_local_baseline(file_id, version, &hash)?;
            let back = db.get_file_contract_state(file_id)?;
            Ok(match back {
                Some(c) if c.local_base_version == version && c.local_hash.is_some() => Ok(()),
                _ => Err("the write did not stick (read back differs)".to_string()),
            })
        });
        match done {
            Ok(Ok(Ok(()))) => eprintln!("open proof: written ok (version {version})"),
            Ok(Ok(Err(why))) => eprintln!("open proof: not written: {why}"),
            Ok(Err(error)) => eprintln!("open proof: not written: state error: {error}"),
            Err(_) => eprintln!("open proof: not written: the local state is not available"),
        }
    }

    /// The key of the session `turn` a read of a local copy is for, copied under the session-write lock as every
    /// other hand-over copies it (never while a session change is half done). The read's hand-over then asks whether
    /// it is still that session ([`Self::session_is_still`]). One place for both reads of a local copy (the copies an
    /// open always read, and a staged save: `viewer_staged.rs`), each asked beside a `local_state()` that a locked
    /// screen refuses.
    fn key_for_the_hand_over(&self, turn: SessionGeneration) -> Result<Zeroizing<[u8; 32]>, OpenFileError> {
        if self.acct.session.is_poisoned() {
            return Err(OpenFileError::NotSignedIn);
        }
        self.acct
            .while_session_is(&self.writes, turn, |current| Zeroizing::new(current.master_key))
            .ok_or(OpenFileError::NotSignedIn)
    }

    /// The id the file's row has now: a window keeps the id it was opened with, also when the file landed under another.
    fn id_of_the_row(&self, file_id: &str) -> String {
        self.local_state()
            .ok()
            .and_then(|state| state.with(|db| super::viewer_edit_api::row_id_of(db, file_id)).ok()?.ok())
            .unwrap_or_else(|| file_id.to_string())
    }

    /// Whether anything stands at the file's place on this computer.
    fn is_placed(&self, file_id: &str, entry: &crate::state_db::FileEntry) -> bool {
        let mut there = false;
        if crate::file_provider_port::local_copies_are_finders() {
            crate::file_provider_port::with_finder_copy(file_id, &mut |path| {
                there = std::fs::symlink_metadata(path).is_ok();
            });
        }
        there || self.local_copy_path(entry).is_some_and(|path| std::fs::symlink_metadata(path).is_ok())
    }

    fn open_local_copy(
        &self,
        file_id: &str,
        max_bytes: u64,
        cancel: &AtomicBool,
        finders: bool,
        proving: bool,
        use_staged: StagedUse,
    ) -> Result<LocalCopy, OpenFileError> {
        let began = std::time::Instant::now();
        let turn = self.acct.session_generation();
        let (window, at) = (file_id, self.id_of_the_row(file_id));
        let file_id = at.as_str();
        // The row and whether its copy is behind, in one visit to the local state.
        let (entry, behind, unversioned) = self
            .local_state()
            .map_err(refused)?
            .with(|db| {
                let Some(entry) = db.get_file(file_id)? else {
                    return Ok((None, false, false));
                };
                Ok::<_, rusqlite::Error>((Some(entry), copy_is_behind(db, file_id)?, version_not_told(db, file_id)?))
            })
            .map_err(refused)?
            .map_err(|_| OpenFileError::Failed)?;
        let state_ms = ms_of(began.elapsed());
        let entry = entry.ok_or(OpenFileError::NotFound)?;
        if entry.is_dir() {
            return Err(OpenFileError::NotFound);
        }
        let Some(recorded) = on_this_pc(&entry.status) else {
            return Ok(LocalCopy::NotHere);
        };
        // A save of this file is staged here and waiting for its upload: its staged copy is the newest the person
        // saved, whatever the copy in Finder or in the account's folder is (neither holds it). Read before they are
        // asked, and before the "behind" rule, which is about those copies. Not read: nothing is staged, the staged
        // copy cannot be read or is not the version the local state holds; the copies below are asked as before.
        if recorded == OnThisPc::NotSentYet
            && let Some(copy) = self.open_staged_copy(file_id, window, max_bytes, cancel, turn, use_staged)?
        {
            return Ok(LocalCopy::Opened(copy));
        }
        // No version of this file is ever told here, so no copy of it is known to be the newest: Beebeeb's is shown.
        if unversioned && recorded == OnThisPc::InSync && !proving {
            tracing::info!("viewer: local copy not the current version, or none is known (shared on its own)");
            return Ok(LocalCopy::Behind);
        }
        // mac-247: the bytes this viewer saved last, when the row is still at the version they became: read from memory
        // (never written anywhere), so the open right after a save is local on a Mac before Finder holds the new copy.
        if recorded == OnThisPc::InSync
            && !proving
            && let Some(version) = self
                .local_state()
                .ok()
                .and_then(|s| s.with(|db| db.get_file_contract_state(file_id)).ok())
                .and_then(Result::ok)
                .flatten()
                .map(|contract| contract.current_version)
            && let Some(bytes) = super::viewer_edit_api::saved_copy(turn, file_id, version)
            && bytes.len() as u64 <= max_bytes
            && u64::try_from(entry.size_bytes).ok() == Some(bytes.len() as u64)
        {
            tracing::info!(version, "viewer: local copy is the bytes this viewer saved");
            return Ok(LocalCopy::Opened(OpenedLocalCopy {
                session: turn,
                bytes,
                copy: OnThisPc::InSync,
                staged: None,
            }));
        }
        // mac-252: the bytes this run opened from the server at the version the row still holds, for the viewer only.
        if recorded == OnThisPc::InSync
            && !proving
            && finders
            && let Some(version) = self
                .local_state()
                .ok()
                .and_then(|s| s.with(|db| db.get_file_contract_state(file_id)).ok())
                .and_then(Result::ok)
                .flatten()
                .map(|contract| contract.current_version)
            && let Some(bytes) = opened_copy(&self.acct, turn, file_id, version)
            && bytes.len() as u64 <= max_bytes
            && u64::try_from(entry.size_bytes).ok() == Some(bytes.len() as u64)
        {
            eprintln!("open: local copy is the bytes opened earlier this run (version {version})");
            return Ok(LocalCopy::Opened(OpenedLocalCopy {
                session: turn,
                bytes,
                copy: OnThisPc::InSync,
                staged: None,
            }));
        }
        // A copy of an older version than the one the local state holds is never
        // read: the viewer labels what it shows with that version, and an edit saved from older bytes under it
        // would replace the newer version without the two-versions question. Before the size check below: the
        // pull has already moved the row's size to the newer version's. Its own answer, never `not_read()`: a
        // copy with a change that is not sent is not "unreadable", and Beebeeb's newer version is what is shown.
        if behind && !proving {
            tracing::info!(status = ?entry.status, "viewer: local copy not the current version, or none is known (no recorded version or hash of its bytes)");
            // Dm-234: which check failed, for the Mac's stderr (numbers and words only).
            let why = self
                .local_state()
                .ok()
                .and_then(|s| s.with(|db| copy_behind_reason(db, file_id)).ok().and_then(Result::ok).flatten())
                .unwrap_or_else(|| "reason not readable".into());
            eprintln!("open: local copy behind: {why}");
            // A new file that landed and was not placed yet: there is no copy here to be behind.
            if recorded == OnThisPc::InSync && !self.is_placed(file_id, &entry) {
                return Ok(LocalCopy::NotHere);
            }
            return Ok(LocalCopy::Behind);
        }
        // The hand-over below asks whether it is still the session the read is for.
        let key = self.key_for_the_hand_over(turn)?;
        // A copy that is the version Beebeeb has may be downloaded instead; one with a change that is not sent
        // may not.
        let not_read = || match recorded {
            OnThisPc::InSync => {
                tracing::info!("viewer: no copy of this file could be read here (Finder's or the engine's own)");
                Ok(LocalCopy::NotHere)
            }
            OnThisPc::NotSentYet => Err(OpenFileError::CopyNotReadable),
        };
        let finding = std::time::Instant::now();
        // This process's own fetch of the file is refused until the read is over: a file that stops being
        // wholly on disk between the check and the open is not downloaded by the open.
        let _no_fetch = crate::no_fetch_scope::enter(&[file_id]);
        let still = || self.acct.session_unchanged_since(turn);
        // The copy at `path`, read whole. `Ok(None)`: it is not wholly there, or could not be read.
        let read_at = |path: &Path| -> Result<Option<Zeroizing<Vec<u8>>>, OpenFileError> {
            let mut tries = 0;
            loop {
                let Some(length) = wholly_here(path) else {
                    return Ok(None);
                };
                if length > max_bytes {
                    return Err(OpenFileError::TooLarge { size: length });
                }
                match read_bounded(path, length, max_bytes, cancel, &still) {
                    Ok(bytes) => return Ok(Some(bytes)),
                    Err(ReadStopped::Refused(error)) => return Err(error),
                    // It went away, or cannot be read, between the check and the read: the download is the way
                    // for a copy in sync.
                    Err(ReadStopped::Unreadable) => return Ok(None),
                    // It is being written: its length is asked again, a few times. Then it could not be read for
                    // now (never the version Beebeeb has in its place: this copy is the newer one).
                    Err(ReadStopped::Grew) if tries < GREW_TRIES => tries += 1,
                    Err(ReadStopped::Grew) => return Err(OpenFileError::CopyNotReadable),
                }
            }
        };
        // Dm-72: Finder's copy on a Mac, for a file in sync. One whose length is not the synced size is not read as
        // the file (a change made in Finder reaches Beebeeb through the File Provider, never from here).
        let mut finders_copy = None;
        if finders && recorded == OnThisPc::InSync && crate::file_provider_port::local_copies_are_finders() {
            let synced_size = u64::try_from(entry.size_bytes).ok();
            let mut answer = Ok(None);
            let mut said = "Finder's copy: the system named no place for the item (not materialised, or the gate was busy)";
            crate::file_provider_port::with_finder_copy(file_id, &mut |path| {
                answer = match wholly_here(path) {
                    Some(length) if Some(length) == synced_size => {
                        said = "Finder's copy: unreadable";
                        read_at(path)
                    }
                    Some(_) => {
                        said = "Finder's copy: length differs from the synced size";
                        Ok(None)
                    }
                    None => {
                        said = "Finder's copy: not a plain file wholly on disk (dataless or gone)";
                        Ok(None)
                    }
                };
            });
            finders_copy = answer?.filter(|bytes| Some(bytes.len() as u64) == synced_size);
            // What Finder was given is on record before Finder has taken it, and it may never have: a copy with other
            // bytes than the ones on record is an older one, whatever its length.
            if !proving && finders_copy.is_some() {
                let agreed = self
                    .local_state()
                    .ok()
                    .and_then(|s| s.with(|db| db.get_file_contract_state(file_id)).ok())
                    .and_then(Result::ok)
                    .flatten()
                    .and_then(|contract| contract.local_hash);
                finders_copy = finders_copy.filter(|bytes| {
                    let agreed = agreed.as_ref();
                    agreed.is_none_or(|hash| *hash == crate::engine_bridge::sha256_hex(bytes))
                });
            }
            if finders_copy.is_none() && proving {
                eprintln!("open proof: {said}");
            }
        }
        let finder_ms = ms_of(finding.elapsed());
        let reading = std::time::Instant::now();
        let finders_was_read = finders_copy.is_some();
        let bytes = match finders_copy {
            Some(bytes) => bytes,
            None => {
                let Some(path) = self.local_copy_path(&entry) else {
                    return not_read();
                };
                match read_at(&path)? {
                    Some(bytes) => bytes,
                    None => return not_read(),
                }
            }
        };
        // Dm-211: where the time of a local read goes (numbers only): the local state, Finder's copy (the File
        // Provider's lookup and the read of it), and the read of the engine's own folder's copy.
        tracing::info!(
            state_ms,
            finder_ms,
            read_ms = ms_of(reading.elapsed()),
            "viewer: local copy read"
        );
        if !self.session_is_still(turn, &key) {
            return Err(OpenFileError::NotSignedIn);
        }
        if recorded == OnThisPc::InSync && finders_was_read && !proving {
            let version = self
                .local_state()
                .ok()
                .and_then(|s| s.with(|db| db.get_file_contract_state(file_id)).ok())
                .and_then(Result::ok)
                .flatten()
                .map_or(0, |contract| contract.current_version);
            eprintln!("open: local copy is Finder's downloaded copy (version {version})");
        }
        // A copy whose length is not the synced size was changed here, whatever the row says so far.
        let copy = if recorded == OnThisPc::InSync && u64::try_from(entry.size_bytes).ok() == Some(bytes.len() as u64) {
            OnThisPc::InSync
        } else {
            OnThisPc::NotSentYet
        };
        Ok(LocalCopy::Opened(OpenedLocalCopy {
            session: turn,
            bytes,
            copy,
            staged: None,
        }))
    }

    /// Where the file at `rel_path` of the local state is in the account's folder on this computer. `None`: no
    /// folder is known, the path is not one below it, or its name leads to a different file here (a Windows
    /// short name): that file is never read as this one.
    fn local_copy_path(&self, entry: &crate::state_db::FileEntry) -> Option<PathBuf> {
        let root = match self.configured_sync_root().ok()? {
            Some(root) => root,
            // No folder named in the settings: the identity's own, as `Engine::sync_root` answers. A test names
            // its folder or has none (it never reads the developer's own).
            #[cfg(not(any(test, feature = "test-support")))]
            None => crate::config::default_sync_root_suggestion(self.identity),
            #[cfg(any(test, feature = "test-support"))]
            None => return None,
        };
        // As the Files window resolves a row for the system's Open: below the folder, by plain names only.
        let path = crate::file_ops::full_path(&root, &self.rel_on_disk(entry)?).ok()?;
        (matches!(crate::name_alias::conflict_below(&root, &path), Ok(None)) && self.place_is_this_rows(&root, entry))
            .then_some(path)
    }

    /// Where `entry` is below the folder on this computer (`state_db::moved_places`). `None`: it cannot be asked.
    pub(crate) fn rel_on_disk(&self, entry: &crate::state_db::FileEntry) -> Option<String> {
        self.local_state().ok()?.with(|db| db.disk_path_of(&entry.file_id, &entry.path)).ok()?.ok()
    }

    /// Whether the entry at `entry`'s place below `root` is this row's, asked of the local state: not another row's
    /// whose name differs only by case, or that has the same name (`drive_v2::case_place`). One that cannot be asked
    /// is not read as this row's.
    pub(crate) fn place_is_this_rows(&self, root: &std::path::Path, entry: &crate::state_db::FileEntry) -> bool {
        let Ok(state) = self.local_state() else {
            return false;
        };
        matches!(
            state.with(|db| crate::drive_v2::case_place::place_is_another_rows(db, root, entry)),
            Ok(Ok(false))
        )
    }
}

/// Whether the copy on this computer is behind the version the local state holds for `file_id` (`current_version`):
/// the version its bytes are is the agreed content's (`local_base_version`, while `local_hash` is recorded), else the
/// version the fetches served (`fetched_content`) when they all served that one version, as the sync's own reading
/// of a sync-folder file has it (`engine_bridge::syncflow`). Not known is behind too: neither recorded, or fetches of
/// more than one version (mixed: the bytes are none of them), is not provably the version Beebeeb has. A file at
/// version 0 (never landed in Beebeeb) is never behind.
pub(super) fn copy_is_behind(db: &crate::state_db::StateDb, file_id: &str) -> rusqlite::Result<bool> {
    Ok(copy_behind_reason(db, file_id)?.is_some())
}

/// Dm-234: the same rule with its reason, in words and version numbers only: None is not behind.
pub(super) fn copy_behind_reason(db: &crate::state_db::StateDb, file_id: &str) -> rusqlite::Result<Option<String>> {
    let Some(contract) = db.get_file_contract_state(file_id)? else {
        return Ok(Some("no record of the file in the local state".into()));
    };
    if contract.current_version <= 0 {
        return Ok(None);
    }
    let current = contract.current_version;
    let (copy, why) = match contract.local_hash {
        Some(_) => (
            Some(contract.local_base_version).filter(|version| *version > 0),
            format!("no materialised record (agreed version {}, hash recorded)", contract.local_base_version),
        ),
        // A mixed candidate (no hash) is not one version's bytes.
        None => {
            let fetched = db.fetched_content(file_id)?;
            let why = match fetched {
                None => "no materialised record and hash missing (nothing agreed, no fetch recorded)".to_string(),
                Some((version, None)) => {
                    format!("hash missing: fetches of more than one version (lowest {version}), none agreed")
                }
                Some((version, Some(_))) => format!("fetched version {version}"),
            };
            (fetched.and_then(|(version, hash)| hash.map(|_| version)), why)
        }
    };
    Ok(match copy {
        None => Some(why),
        Some(version) if version < current => Some(format!("record version {version} != current version {current}")),
        Some(_) => None,
    })
}

/// Whether `file_id` is a file shared with this person on its own (not in a shared folder): the list of shares names no
/// version, so its row's `current_version` says nothing of what the owner uploaded since.
fn version_not_told(db: &crate::state_db::StateDb, file_id: &str) -> rusqlite::Result<bool> {
    Ok(db
        .get_file_contract_state(file_id)?
        .is_some_and(|contract| contract.is_shared() && contract.shared_root_id.as_deref() == Some(file_id)))
}

fn ms_of(elapsed: std::time::Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// Whether `metadata` describes a plain file whose every byte is on this computer: core's reading of it, the
/// one the backup takes for a source file, on every platform (Windows: not offline and no recall on open or on
/// data access; macOS: not dataless). A link, a folder, a pipe or a device is not a plain file.
pub(crate) fn is_plain_and_wholly_here(metadata: &std::fs::Metadata) -> bool {
    let attrs = beebeeb_backup::attrs_of(metadata);
    is_read_here(attrs.is_dir, attrs.is_link, attrs.not_local)
}

/// The rule over what core read: only a plain file (no folder, no link or special file) whose bytes are here.
fn is_read_here(is_dir: bool, is_link: bool, not_local: bool) -> bool {
    !(is_dir || is_link || not_local)
}

/// The length of the plain file at `path` when every byte of it is on disk, asked from its attributes alone
/// (nothing is opened for data). `None`: not a plain file (a link, a folder, a pipe, gone), or not wholly on
/// disk.
fn wholly_here(path: &Path) -> Option<u64> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    is_plain_and_wholly_here(&metadata).then_some(metadata.len())
}

/// Opens `path` for the read. Unix: a link is never followed, and the open never waits (a pipe put where the
/// file was is opened at once, and refused by the check through the handle).
pub(crate) fn open_for_the_read(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options.open(path)
}

/// How often a copy that grew while it was read is read again.
const GREW_TRIES: u32 = 3;

enum ReadStopped {
    /// Cancelled, the session moved on, or the file is past the limit.
    Refused(OpenFileError),
    Unreadable,
    /// The file is longer than the length it was read for, and (so far) within the limit.
    Grew,
}

/// The file at `path` into one buffer that is wiped when dropped, in pieces with `cancel` and `still` asked
/// between them. The buffer is sized once, for `length` + 1 bytes and never more than `max_bytes` + 1, and the
/// read never goes past it: no earlier copy of the content is left behind by a growing allocation, and a file
/// that is longer than `length` by now costs one byte more, not the file.
fn read_bounded(
    path: &Path,
    length: u64,
    max_bytes: u64,
    cancel: &AtomicBool,
    still: &dyn Fn() -> bool,
) -> Result<Zeroizing<Vec<u8>>, ReadStopped> {
    const PIECE: usize = 1 << 20;
    let file = open_for_the_read(path).map_err(|_| ReadStopped::Unreadable)?;
    // Asked again through the handle, on every platform: it describes the file the read then reads, whatever
    // was put at the path since the check before.
    match file.metadata() {
        Ok(metadata) if is_plain_and_wholly_here(&metadata) => {}
        _ => return Err(ReadStopped::Unreadable),
    }
    let ceiling = max_bytes.saturating_add(1);
    let room = usize::try_from(length.saturating_add(1).min(ceiling)).map_err(|_| ReadStopped::Unreadable)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(room));
    let mut file = file;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(ReadStopped::Refused(OpenFileError::Cancelled));
        }
        if !still() {
            return Err(ReadStopped::Refused(OpenFileError::NotSignedIn));
        }
        // Never past the buffer's own room.
        let want = PIECE.min(bytes.capacity() - bytes.len());
        if want == 0 {
            break;
        }
        let at = bytes.len();
        bytes.resize(at + want, 0);
        let read = match file.read(&mut bytes[at..]) {
            Ok(read) => read,
            Err(_) => return Err(ReadStopped::Unreadable),
        };
        bytes.truncate(at + read);
        if read == 0 {
            break;
        }
    }
    if bytes.len() as u64 > max_bytes {
        return Err(ReadStopped::Refused(OpenFileError::OverLimit));
    }
    // The file ended where its length said, or the buffer is full: one more byte means it grew.
    if bytes.len() as u64 > length {
        return Err(ReadStopped::Grew);
    }
    Ok(bytes)
}

impl<C: CredentialStores> Engine<C> {
    /// The runtime a person's open downloads on (dm-125): two threads of its own, made at the first open.
    pub(super) fn open_runtime(&self) -> &tokio::runtime::Runtime {
        self.open_runtime.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("beebeeb-open")
                .build()
                .expect("the open's runtime")
        })
    }

    /// The client `session`'s opens share ([`OpensClient`]): the one of an open a moment ago, else a new one made of
    /// `token` and `key`, the copies the caller took from that session.
    pub(super) fn opens_api(&self, session: SessionGeneration, token: String, key: &[u8; 32]) -> Arc<ApiClient> {
        let token = Zeroizing::new(token);
        let mut slot = OPENS_CLIENT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let found = slot
            .as_mut()
            .filter(|held| {
                std::ptr::eq(held.acct.as_ptr(), Arc::as_ptr(&self.acct))
                    && held.session == session
                    && held.api_base == self.config.api_base
                    && is_recent(held.used, OPENS_CLIENT_KEPT)
            })
            .and_then(|held| {
                held.used = SystemTime::now();
                held.api.upgrade()
            });
        if let Some(api) = found {
            return api;
        }
        let api = Arc::new(ApiClient::new(self.config.api_base.clone(), token.to_string(), *key));
        *slot = Some(OpensClient {
            acct: Arc::downgrade(&self.acct),
            session,
            api_base: self.config.api_base.clone(),
            api: Arc::downgrade(&api),
            used: SystemTime::now(),
        });
        drop(slot);
        let (kept, acct) = (Arc::clone(&api), Arc::downgrade(&self.acct));
        self.open_runtime().spawn(async move {
            loop {
                tokio::time::sleep(ASK_EVERY).await;
                let wanted = acct.upgrade().is_some_and(|acct| acct.session_unchanged_since(session))
                    && OPENS_CLIENT
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .as_ref()
                        .is_some_and(|held| {
                            std::ptr::eq(held.api.as_ptr(), Arc::as_ptr(&kept)) && is_recent(held.used, OPENS_CLIENT_KEPT)
                        });
                if !wanted {
                    break;
                }
            }
        });
        api
    }

    /// The content of the file `file_id`, downloaded and decrypted in memory for the session in memory, by the
    /// download path every hydrate uses. See the module's doc for what is (not) written and the session rule.
    ///
    /// A file over `max_bytes` by its stated size is [`OpenFileError::TooLarge`] before a chunk is asked for;
    /// one that passes it while it downloads is [`OpenFileError::OverLimit`]. `progress` is
    /// `(decrypted bytes, bytes in all)`, called from the download as it goes: it must be cheap. Once `cancel` is
    /// set, or the session changes, the download is dropped within [`ASK_EVERY`]: what was decrypted until then
    /// is wiped, and the answer is [`OpenFileError::Cancelled`] or [`OpenFileError::NotSignedIn`].
    pub fn open_file_in_memory(
        &self,
        file_id: &str,
        max_bytes: u64,
        progress: &(dyn Fn(u64, u64) + Send + Sync + 'static),
        cancel: &AtomicBool,
    ) -> Result<OpenedFile, OpenFileError> {
        let session = self.acct.session_generation();
        // The token and the key of the session that is in memory now, copied the way every other hand-over copies
        // them (`AccountRuntime::while_session_is`): under the engine's session-write lock, so never while a lock,
        // a sign-out or a sign-in is half done, and only while the generation is still `session`. Both are copies
        // of their own in `Zeroizing`s, wiped when this call ends; the opens' client ([`OpensClient`]) holds its own,
        // wiped when the session moves on or a moment after the last open. Then
        // the account-bound handle (it answers nothing for a session the server ended, and nothing once the
        // session moved on).
        if self.acct.session.is_poisoned() {
            return Err(OpenFileError::NotSignedIn);
        }
        let (mut token, key) = self
            .acct
            .while_session_is(&self.writes, session, |current| {
                (Zeroizing::new(current.token.clone()), Zeroizing::new(current.master_key))
            })
            .ok_or(OpenFileError::NotSignedIn)?;
        let state = self.local_state_for_changes().map_err(refused)?;
        let at = self.id_of_the_row(file_id);
        let file_id = at.as_str();
        // Dm-231: the version the row holds BEFORE the download: the bytes are at least that version's, so a
        // proof recorded under it can say less than the bytes are, never more.
        let version_before = self
            .local_state()
            .ok()
            .and_then(|s| s.with(|db| db.get_file_contract_state(file_id)).ok().and_then(Result::ok).flatten())
            .map_or(0, |contract| contract.current_version);
        let fetched = state
            .with_shared(|db| {
                // dm-125: a client and a runtime of the opens' own, not the session's shared one (the Photos grid's and
                // the thumbnails' 429 pause, connections and tasks): a person's open goes first, never behind them.
                let api = self.opens_api(session, std::mem::take(&mut *token), &key);
                let bridge = EngineBridge::new(self.identity, db, api);
                self.open_runtime().block_on(async {
                    let mut fetch = std::pin::pin!(bridge.open_in_memory(file_id, max_bytes, Some(progress)));
                    loop {
                        match tokio::time::timeout(ASK_EVERY, fetch.as_mut()).await {
                            Ok(done) => break Ok(done),
                            Err(_) if cancel.load(Ordering::SeqCst) => break Err(OpenFileError::Cancelled),
                            Err(_) if !self.acct.session_unchanged_since(session) => {
                                break Err(OpenFileError::NotSignedIn);
                            }
                            Err(_) => {}
                        }
                    }
                })
            })
            // The session changed or ended while the download ran: what it answered was dropped (and wiped) in the
            // handle, and the refusal keeps its kind.
            .map_err(refused)??;
        let bytes = match fetched.map_err(failure)? {
            InMemoryOpen::Opened(bytes) => bytes,
            InMemoryOpen::TooLarge { size } => return Err(OpenFileError::TooLarge { size }),
            InMemoryOpen::OverLimit { .. } => return Err(OpenFileError::OverLimit),
        };
        if cancel.load(Ordering::SeqCst) {
            return Err(OpenFileError::Cancelled);
        }
        // The hand-over: only while the session in memory is the one the token and the key were copied from,
        // asked with no session change half done. Content decrypted for a session that is ending is wiped here.
        if !self.session_is_still(session, &key) {
            return Err(OpenFileError::NotSignedIn);
        }
        self.prove_local_copy(file_id, version_before, max_bytes, cancel, &bytes);
        // mac-252: only where Finder's copy is the local one (a Mac); elsewhere the copy on disk answers.
        if crate::file_provider_port::local_copies_are_finders() {
            keep_opened_copy(&self.acct, session, file_id, version_before, &bytes);
            // Mac-269: Finder keeps the file downloaded too, for the next open after a relaunch.
            crate::file_provider_port::request_finder_download(file_id);
        }
        Ok(OpenedFile { session, bytes })
    }
}

#[cfg(test)]
mod opened_kept_tests {
    use super::*;

    fn account(id: &str) -> Arc<AccountRuntime> {
        Arc::new(AccountRuntime::new(crate::account::AccountId(id.into())))
    }

    #[test]
    fn serves_same_version_and_session_only_bounded_and_wiped() {
        let acct = account("opened-kept");
        let s = SessionGeneration::for_test(7);
        keep_opened_copy(&acct, s, "f1", 3, b"abc");
        assert_eq!(opened_copy(&acct, s, "f1", 3).as_deref().map(|v| v.as_slice()), Some(&b"abc"[..]));
        // The row moved on / another file: not served.
        assert!(opened_copy(&acct, s, "f1", 4).is_none());
        assert!(opened_copy(&acct, s, "f2", 3).is_none());
        // Another session generation: not served.
        let other = SessionGeneration::for_test(8);
        assert!(opened_copy(&acct, other, "f1", 3).is_none());
        // No version known: nothing kept.
        keep_opened_copy(&acct, s, "f9", 0, b"x");
        assert!(opened_copy(&acct, s, "f9", 0).is_none());
        // At most four files, oldest out first.
        for i in 0..6 {
            keep_opened_copy(&acct, s, &format!("g{i}"), 1, b"z");
        }
        assert!(opened_copy(&acct, s, "g0", 1).is_none() && opened_copy(&acct, s, "g1", 1).is_none());
        assert!(opened_copy(&acct, s, "g2", 1).is_some() && opened_copy(&acct, s, "g5", 1).is_some());
        // The session end wipes all of this account's.
        wipe_opened_copies(&acct);
        assert!(opened_copy(&acct, s, "g5", 1).is_none());
    }

    /// Two accounts with the same session number, file and version: each finds, bounds and wipes only its own.
    #[test]
    fn a_copy_belongs_to_its_account() {
        let first = account("opened-kept-first");
        let second = account("opened-kept-second");
        let s = SessionGeneration::for_test(7);
        keep_opened_copy(&first, s, "f1", 3, b"first");
        keep_opened_copy(&second, s, "f1", 3, b"second");
        assert_eq!(opened_copy(&first, s, "f1", 3).as_deref().map(|v| v.as_slice()), Some(&b"first"[..]));
        assert_eq!(opened_copy(&second, s, "f1", 3).as_deref().map(|v| v.as_slice()), Some(&b"second"[..]));
        // The end of the first's session.
        wipe_opened_copies(&first);
        assert!(opened_copy(&first, s, "f1", 3).is_none());
        assert_eq!(opened_copy(&second, s, "f1", 3).as_deref().map(|v| v.as_slice()), Some(&b"second"[..]));
        // More files of the first than one account keeps.
        for i in 0..5 {
            keep_opened_copy(&first, s, &format!("g{i}"), 1, b"z");
        }
        assert!(opened_copy(&first, s, "g0", 1).is_none());
        assert_eq!(opened_copy(&second, s, "f1", 3).as_deref().map(|v| v.as_slice()), Some(&b"second"[..]));
    }
}

/// a 403 and a version that kept changing are named, never said as a failed decryption.
#[cfg(test)]
mod refusal_words_tests {
    use super::*;

    fn refused(direct: DirectError) -> OpenFileError {
        failure(EngineError::Api(anyhow::Error::new(direct)))
    }

    #[test]
    fn failure_names_a_403_as_no_access() {
        assert_eq!(refused(DirectError::Refused(403)).kind(), "no_access");
        // The other answers keep their kinds.
        assert_eq!(refused(DirectError::Refused(401)).kind(), "session_ended");
        assert_eq!(refused(DirectError::Refused(404)).kind(), "not_found");
        assert_eq!(refused(DirectError::Refused(410)).kind(), "failed");
        assert_eq!(refused(DirectError::Corrupt).kind(), "failed");
    }

    #[test]
    fn failure_names_a_version_that_kept_changing() {
        assert_eq!(refused(DirectError::VersionChanged).kind(), "changed_while_opening");
    }
}
