//! Photos on the real engine: [`EnginePhotos`], the `PhotosSource` of the running app.
//!
//! Where each thing comes from:
//! - the library (days, photos, totals, the open photo, details, kept): [`Engine::photos_library`], the photos and
//!   videos of the signed-in account's LOCAL STATE (what this PC knows of the account, as Files shows it), read
//!   through the account-bound handle. A day is the local date of when the photo was taken, as Beebeeb keeps it (the
//!   creation time the uploading device gave, stored with the row: [`LibraryPhoto::date`]); a photo no list gave one
//!   for stands in with its row's modified time. A thumbnail replaced or any other server operation moves neither.
//!   The capture time inside the encrypted file is not read: nothing is decrypted to date a photo.
//! - devices: the device folders under the Backups root that hold a photo (`LibraryPhoto::device`). Whether one
//!   shows is kept here, in memory, for the session (the engine has no setting for it).
//! - thumbnails: the shared store (`engine_host/thumbs.rs`), in memory only.
//! - Move to Trash and Undo: the Files window's calls ([`TrashCalls`]: `Engine::trash_items_for` /
//!   `undo_trash_for`), bound to the session and the account of the press; Undo sends the stamp of the move.
//! - Keep on this PC: [`Engine::set_kept_for`], for the session of the press.
//! - Photo sources' folders and the devices' backup line: `folders`, a folder's `set_shown`, `add_folder` and
//!   `remove_folder`, and `backup_status` (`photos_folders.rs`; the engine keeps the folders from Files the account
//!   added). The window's folder dialog (Files' Move-to dialog, in its choose-only mode) hands the chosen folder to
//!   `add_folder`.
//! - Move…: `file_items` hands the files behind the photos to Files' folder dialog, which moves them. A refused
//!   folder change is told to the window once (`folder_refused`).
//! - not bound (the PR lists why): the window's controls whose work no source method carries (Original,
//!   playing a video, Share, Rename, Search, Version history) say "not available in this version yet"
//!   (`frames/photos/session.rs`).
//!
//! Nothing is drawn before the engine answered: a change is only asked in the call; what it did arrives through
//! [`PhotosSource::pump`], per item. A photo Beebeeb moved to Trash leaves the library here at that answer (the
//! local state follows later), and is put back at the answer of its Undo.
//!
//! When it reads: a moment after the window is there, with the pictures of the first screen (`PhotosSource::ahead`), when
//! the Photos section opens and the library is missing or older than [`FRESH_FOR`], after a change was answered, and when
//! a sync check finished (`PhotosSource::refresh`). Never from a draw call: every accessor only reads what is here.
//!
//! Session rule: the library carries the session it was read for; every accessor compares it with
//! [`Engine::session_turn`] before it hands out a name or an id, and `forget` (the window's poll, on a gate or
//! account change) clears everything. An answer that lands under another session or account is dropped. A
//! `PhotoId` is a number this source hands out per file id; a number is never handed out twice, so one held across
//! an account change names nothing.
//!
//! Thread rule: the read and each change run on a worker of their own and send their answer down one channel,
//! taken in by `pump`; the worker wakes the window ([`Engine::wake_host`]).
//!
//! Must not: log a name, an id or a path.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::photos_api::{LibraryPhoto, ThumbCut};
use beebeeb_engine::app::preview_grade_api::kept_matches;
use beebeeb_engine::app::{CredentialStores, Engine, LocalStateRefused};
use beebeeb_engine::state_db::date_is_known;
use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone};
use rune::Pixels;

use super::files_trash::TrashCalls;
use super::log;
use super::media::HelperPicture;
use super::preview_upgrade::{EngineUpgrades, HostDecoder, PreviewUpgrades, UpgradeFrom, UpgradeState, Upgrader};
use super::stamp::{Stamp, stamp};
use super::thumbs::EngineThumbStore;
use crate::engine_host::viewer::viewer_picture;
use crate::frames::files::source::{Action, ActionError, Change};
use crate::frames::photos::source::{
    Answered, BackupStatus, Day, Detail, Device, DeviceKind, Folder, Kind, Left, Loaded, OlderPreview, OriginalAnswer,
    Photo, PhotoId, PhotosSource, Pumped, Shape, SourceRef, StripItem, Totals, Viewing,
};
use crate::media::StopReason;
use crate::media::player::{MediaItem, PlayerHandle, Press, Refusal};
use crate::source::DriveItem;
use beebeeb_engine::photo_previews::{PreviewGrade, PreviewSetting, PreviewState};
use beebeeb_engine::preview_store::{PictureFormat, PictureSlot, StoredPicture};
use beebeeb_media_protocol::KindHint;

#[cfg(test)]
#[path = "photos_tests.rs"]
mod tests;
// Photo sources' folders and the devices' backup line.
#[path = "photos_folders.rs"]
mod photos_folders;

/// Whether this PC can play video: Windows, with the helper next to the app.
fn playback_here() -> bool {
    cfg!(windows) && crate::media::transport::helper_exe().is_some()
}

/// A library this recent is not read again when the Photos section opens.
pub const FRESH_FOR: Duration = Duration::from_secs(30);

/// How many neighbours the strip under an open photo shows on each side.
const STRIP_REACH: usize = 4;

/// How many of the newest photos are made ready before Photos is opened for the first time: a screen of the smallest
/// tiles (seven across).
const AHEAD: usize = 42;

/// One day of one view of the library: its title and the places of its photos in `Library::photos`.
struct DayOf {
    title: String,
    items: Vec<usize>,
}

/// The library as it was read, grouped once: the accessors only index it.
struct Library {
    session: SessionGeneration,
    /// The local date the days' titles were made for.
    day: NaiveDate,
    /// Newest first.
    photos: Vec<LibraryPhoto>,
    /// The number handed out for each photo, by place.
    ids: Vec<PhotoId>,
    /// The place of a number.
    place: HashMap<PhotoId, usize>,
    /// The days of what shows (hidden devices left out).
    all: Vec<DayOf>,
    /// The days of each device, by `devices` place.
    by_device: Vec<Vec<DayOf>>,
    /// The places of what shows, in order: the open photo's neighbours and its position.
    shown: Vec<usize>,
    /// What `all` and each device add up to, and how many of `shown` lie in no device's backup: said at every draw.
    totals: Totals,
    device_totals: Vec<Totals>,
    from_files: usize,
    /// One photo of each name ending, by place: whether this PC can show a photo goes by the ending alone.
    endings: Vec<usize>,
}

/// Never the photos: they hold decrypted names.
impl std::fmt::Debug for Library {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Library")
            .field("session", &self.session)
            .field("photos", &self.photos.len())
            .finish_non_exhaustive()
    }
}

enum Answer {
    /// The read with this number, for the stamp it was started under.
    Read(
        u64,
        Stamp,
        Result<(SessionGeneration, Vec<LibraryPhoto>), LocalStateRefused>,
    ),
    /// Keep on this PC, or stop: the file, what was asked, the stamp of the press, and whether it was done.
    Kept(String, bool, Stamp, Result<(), ()>),
    /// The original with this job number has this many bytes of this many.
    OriginalProgress(u64, u64, u64),
    /// The original with this job number: decoded, or what failed.
    OriginalDone(u64, Box<OriginalOutcome>),
    /// The look at the stored preview of this file, with this number, found the one kept on this PC: decoded, and its
    /// words. It shows while the look asks the account about it.
    PreviewKept(u64, String, Pixels, String),
    /// dm-159: the look at the stored preview of this file, with this number, is done.
    Preview(u64, String, Box<Looked>),
}

/// dm-159: how the stored preview of the open photo stands against the account's setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// Not known (nothing asked yet, or the answer failed): nothing is said.
    Unknown,
    /// At the setting's size or larger.
    Fine,
    /// Not the account's own file: only its owner can make a better preview.
    Another,
    /// Lower or missing: `local`: the original is on this PC.
    Lower { local: bool },
}

/// What one look at a photo's stored preview found. Pixels are memory only.
struct Looked {
    verdict: Verdict,
    /// The stored preview, decoded, with its real size and format ("4K HEIC").
    stored: Option<(Pixels, String)>,
    /// The account's setting, when it was read.
    setting: Option<PreviewSetting>,
    /// dm-172: the look itself was refused (the account's setting, the media read or the stored preview): it is
    /// asked again at the next open of the photo.
    failed: bool,
}

/// dm-172: which picture the viewer's stage shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Stored,
    Large,
    Medium,
    /// win-14: the grid's or the filmstrip's thumbnail, held already: shown at once until a whole one is in.
    Small,
}

impl Shown {
    fn word(shown: Option<Shown>) -> &'static str {
        match shown {
            Some(Shown::Stored) => "stored",
            Some(Shown::Large) => "large",
            Some(Shown::Medium) => "medium",
            Some(Shown::Small) => "small",
            None => "none",
        }
    }
}

impl Verdict {
    fn kind(self) -> &'static str {
        match self {
            Verdict::Unknown => "unknown",
            Verdict::Fine => "fine",
            Verdict::Another => "another",
            Verdict::Lower { .. } => "lower",
        }
    }
}

/// dm-232: the preview segment's words when no stored preview shows. "Loading preview" only while a look or this
/// photo's own picture is really being waited for; otherwise what is on the stage.
fn chip_label(shown: Option<Shown>, looking: bool, waiting: bool, original_held: bool) -> String {
    match shown {
        // dm-220: the original is on the stage and no look is out: say so, whatever else is queued.
        None if original_held && !looking => "Original",
        _ if looking || waiting => "Loading preview",
        Some(Shown::Medium | Shown::Small) => "Thumbnail",
        Some(Shown::Large) => "",
        // Stored never gets here (the caller says its words); nothing at all: no picture to wait for.
        _ => "No preview",
    }
    .to_string()
}

/// A draw after a gap this long is the photo opened again (a viewer that is open draws more often).
const REOPEN_GAP: Duration = Duration::from_secs(1);

/// dm-223: how long the chip waits on a look that has not answered (a fetch that hangs, a worker that is gone). Then
/// it stops saying "Loading preview"; a late answer is still taken.
const LOOK_WAIT: Duration = Duration::from_secs(8);

/// The stored preview of the photo that is open, as far as this source has looked (dm-159). Memory only.
struct StoredView {
    file_id: String,
    stamp: Stamp,
    /// The look on its way, by number.
    loading: Option<u64>,
    /// dm-223: when that look was started.
    look_started: Instant,
    /// A look was asked for this photo (a failed one is not asked again by a draw).
    asked: bool,
    pixels: Option<Pixels>,
    /// "4K HEIC"; empty while only the thumbnail shows.
    words: String,
    verdict: Verdict,
    setting: Option<PreviewSetting>,
    /// An upgrade of this photo's preview is running.
    making: bool,
    /// The upgrade was started by itself once for this photo: not again.
    tried: bool,
    /// dm-172: the last look was refused.
    failed: bool,
    /// The last draw of this photo.
    last_seen: Instant,
    /// The first and the last picture shown, for the one log line of this open.
    first: Option<Shown>,
    last: Option<Shown>,
    logged: bool,
    /// dm-232: the "chip loading" line was printed for this photo.
    chip_logged: bool,
}

impl StoredView {
    /// dm-223: a look is out and still within its wait. One that has not answered by then is not "loading" any more.
    fn looking(&self) -> bool {
        !self.asked || (self.loading.is_some() && self.look_started.elapsed() < LOOK_WAIT)
    }

    /// The one log line of an open: counts and kinds only, never an id or a name.
    fn log_open(&mut self) {
        if std::mem::replace(&mut self.logged, true) {
            return;
        }
        log(format!(
            "photos: viewer opened: first={} last={} verdict={} look={}",
            Shown::word(self.first),
            Shown::word(self.last),
            self.verdict.kind(),
            if self.failed { "refused" } else { "answered" },
        ));
    }
}

/// How a long edge is said: "4K", "2K", "1080p", "720p".
pub(crate) fn px_label(px: u32) -> &'static str {
    match px {
        3000.. => "4K",
        2200..=2999 => "2K",
        1600..=2199 => "1080p",
        _ => "720p",
    }
}

fn format_label(format: PictureFormat) -> &'static str {
    match format {
        PictureFormat::Heic => "HEIC",
        PictureFormat::Jpeg => "JPEG",
        PictureFormat::Png => "PNG",
        PictureFormat::Webp => "WebP",
    }
}

/// The verdict for a photo: `state` is what the server lists for it (`None`: not the account's own), `local` whether
/// its original is on this PC.
fn verdict_of(state: Option<&PreviewState>, setting: PreviewSetting, local: bool, own: bool) -> Verdict {
    // Previews off: nothing is judged, so nothing is offered or started.
    if !setting.enabled {
        return Verdict::Unknown;
    }
    match state.map(|state| state.grade(setting)) {
        // Not in the server's list: another person's file says so; an own file the list lacks (new, unread) says nothing.
        None if own => Verdict::Unknown,
        None => Verdict::Another,
        Some(PreviewGrade::Current) => Verdict::Fine,
        Some(PreviewGrade::Lower { .. } | PreviewGrade::Missing) => Verdict::Lower { local },
    }
}

/// How a stored preview is said: "4K HEIC".
fn preview_words(picture: &StoredPicture) -> String {
    format!("{} {}", px_label(picture.px), format_label(picture.format))
}

/// The look at one photo's stored preview, on a worker: the account's setting, the server's facts of the photo, the
/// stored preview (from the store, else fetched) decoded, and whether the original is on this PC. Any failure is
/// `Unknown` (nothing is said); a preview that does not decode leaves the thumbnail.
/// `show`: called first with the preview kept on this PC for this version of the photo, before the account is asked.
fn look_at<C: CredentialStores>(
    engine: &Engine<C>,
    session: SessionGeneration,
    file_id: &str,
    states: &Mutex<StatesHeld>,
    show: impl FnOnce(Pixels, String),
) -> Looked {
    let shown = engine.kept_preview_for(session, file_id).and_then(|mut kept| {
        show(decode_stored(&kept)?, preview_words(&kept));
        // Only what says which preview it is stays, not its bytes.
        kept.bytes = Default::default();
        Some(kept)
    });
    let unknown = Looked {
        verdict: Verdict::Unknown,
        stored: None,
        setting: None,
        failed: true,
    };
    let Ok(setting) = engine.photo_previews_setting_for(session) else {
        return unknown;
    };
    let held = states
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|(at, when, _)| *at == session && when.elapsed() < STATES_FRESH_FOR)
        .map(|(_, _, map)| map.clone());
    let map = match held {
        Some(map) => map,
        None => {
            let Ok(read) = engine.preview_states_for(session) else {
                return unknown;
            };
            let map = Arc::new(read);
            *states.lock().unwrap_or_else(PoisonError::into_inner) = Some((session, Instant::now(), map.clone()));
            map
        }
    };
    let state = map.get(file_id);
    let local = matches!(
        engine.local_picture_copy_for(session, file_id, ORIGINAL_MAX),
        Ok(Some(_))
    );
    // The one that shows already and is still the account's is not read and decoded again.
    let wanted = state
        .filter(|state| state.has_preview)
        .filter(|state| !shown.as_ref().is_some_and(|shown| kept_matches(shown, state)));
    let stored = wanted.and_then(|state| {
        let picture = engine.stored_preview_for(session, file_id, state).ok()?;
        let words = preview_words(&picture);
        Some((decode_stored(&picture)?, words))
    });
    let failed = wanted.is_some() && stored.is_none();
    Looked {
        verdict: verdict_of(state, setting, local, is_own(file_id)),
        stored,
        setting: Some(setting),
        failed,
    }
}

/// Whether `file_id` is the account's own file (an owner id), not one another person shared.
fn is_own(file_id: &str) -> bool {
    matches!(
        beebeeb_core::item_id::item_class(file_id),
        Ok(beebeeb_core::item_id::ItemClass::Owner)
    )
}

/// A stored preview as pixels, on this (a worker's) thread: JPEG, PNG and WebP in this process as every picture
/// here; a HEIC through the confined decoder (the Office service on a Mac, the media helper on Windows).
fn decode_stored(picture: &StoredPicture) -> Option<Pixels> {
    match picture.format {
        PictureFormat::Heic => decode_heic(&picture.bytes, picture.px),
        _ => decode(&picture.bytes),
    }
}

#[cfg(target_os = "macos")]
fn decode_heic(bytes: &[u8], px: u32) -> Option<Pixels> {
    decode_heic_why(bytes, px).ok()
}

/// [`decode_heic`] with the reason there is no picture (the Office service's, in words).
#[cfg(target_os = "macos")]
fn decode_heic_why(bytes: &[u8], px: u32) -> Result<Pixels, Unshowable> {
    use beebeeb_office_protocol::office::PictureKind;
    let mut thumbs =
        super::thumbs::mac::decode_at_why(bytes, PictureKind::Heic, px.clamp(1, 3840)).map_err(|why| Unshowable {
            word: why.word(),
            always: !why.may_pass(),
        })?;
    let pixels = Pixels::new();
    // Moved to the window's picture, not copied.
    pixels.set(thumbs.width, thumbs.height, std::mem::take(&mut *thumbs.rgba));
    Ok(pixels)
}

#[cfg(not(target_os = "macos"))]
fn decode_heic(bytes: &[u8], _px: u32) -> Option<Pixels> {
    super::media::helper_pixels(bytes).ok()
}

/// How long the server's list of the account's previews is kept for the next photo opened.
const STATES_FRESH_FOR: Duration = Duration::from_secs(60);

type StatesHeld = Option<(SessionGeneration, Instant, Arc<HashMap<String, PreviewState>>)>;

/// The original that is downloading for the open photo (one at a time), or is held decoded: memory only.
struct OriginalJob {
    number: u64,
    file_id: String,
    pressed: Stamp,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    /// `Some` once it is decoded. Pressing Original again for the same photo shows these at once: nothing is read or
    /// downloaded a second time.
    pixels: Option<Pixels>,
}

/// Where the bytes of an original came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BytesFrom {
    /// The copy this Mac already holds (Finder's, or what this run opened): nothing was downloaded.
    ThisMac,
    /// Downloaded and decrypted in memory.
    Download,
    /// The picture was already decoded and held for this photo: nothing was read at all.
    Held,
}

impl BytesFrom {
    /// The word of the log line.
    fn word(self) -> &'static str {
        match self {
            BytesFrom::ThisMac => "copy",
            BytesFrom::Download => "download",
            BytesFrom::Held => "held",
        }
    }
}

/// Why bytes that are here were not made into a picture: a word for the log, and whether asking again is no use (the
/// same on every ask: this photo is not tried again in this session).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Unshowable {
    word: &'static str,
    always: bool,
}

/// What failed when the Original did not come: the download (the bytes did not arrive) or the show (they are here and
/// this Mac made no picture of them). The person is told which: the words of the two are not the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OriginalFailed {
    /// The bytes did not come; the word is the log's.
    Download(&'static str),
    /// The bytes are here and no picture was made of them.
    CannotShow(Unshowable),
}

/// What one run of the Original's worker came to, and what is said of it in the log: where the bytes came from, how many
/// there were and how long it took. Counts and words only.
struct OriginalOutcome {
    result: Result<Pixels, OriginalFailed>,
    from: Option<BytesFrom>,
    bytes: usize,
    ms: u64,
}

impl OriginalOutcome {
    fn failed(failed: OriginalFailed, from: Option<BytesFrom>, bytes: usize, began: Instant) -> Self {
        Self {
            result: Err(failed),
            from,
            bytes,
            ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
        }
    }
}

/// w31: why the original of the photo `name` is never downloaded for the Original tab: the decoder in this process
/// opens PNG, JPEG, GIF and WebP only (`viewer_picture::check`), so a HEIC or a RAW came down whole (2 MB to 80 MB
/// each on the owner's account) and was then refused. `None`: a format that opens here, which a HEIC or a RAW is
/// (095, through the confined helper) until this PC answered that it has no decoder for it.
pub(crate) fn original_refused_for(name: &str) -> Option<&'static str> {
    use super::viewer::{Shows, shows};
    if shows(name) == Shows::Picture {
        return None;
    }
    // A Mac decodes a HEIC itself (ImageIO, in the confined Office service): the media helper has no decoder there,
    // which is why this refused every HEIC on a Mac (the owner's 2026-12-14 report).
    if cfg!(target_os = "macos") && HelperPicture::of_name(name) == Some(HelperPicture::Heif) {
        return None;
    }
    // 095: a HEIC or a RAW opens through the confined helper unless this PC is known to have no decoder for it.
    if HelperPicture::of_name(name).is_some_and(|kind| !kind.decoder_missing()) {
        return None;
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    Some(match ext.as_str() {
        "heic" | "heif" => crate::frames::viewers::refusal_text::HEIC_WORDS,
        "dng" | "cr2" | "cr3" | "arw" | "nef" | "raf" | "orf" | "rw2" => {
            crate::frames::viewers::refusal_text::RAW_WORDS
        }
        _ => concat!(
            "This format can\u{2019}t be shown at full size on ",
            beebeeb_engine::device_word!(),
            " yet. This is the preview."
        ),
    })
}

/// An original over this is not downloaded into memory.
const ORIGINAL_MAX: u64 = 256 * 1024 * 1024;

/// What a test's download answers in the engine's place: calls `progress` as it goes, then hands back the bytes.
#[cfg(test)]
type FakeFetch =
    Box<dyn FnOnce(&(dyn Fn(u64, u64) + Send + Sync), &std::sync::atomic::AtomicBool) -> Result<Vec<u8>, ()> + Send>;

/// The picture decoders of this source, started with the first original.
fn decoders() -> &'static rune::ImageCache {
    static DECODERS: std::sync::OnceLock<rune::ImageCache> = std::sync::OnceLock::new();
    DECODERS.get_or_init(|| rune::ImageCache::new(Arc::new(|| {})))
}

/// The bytes as pixels, on this (a worker's) thread. What the file declares is held to the viewer's limits first.
/// The decoder reads a copy of the bytes; it is overwritten once the decoder let go of it.
fn decode(bytes: &[u8]) -> Option<Pixels> {
    decode_why(bytes, "").ok()
}

/// The photo from half its size, both sides at most `max_side`. `None`: it does not decode that way.
fn halved(bytes: &[u8], max_side: u32) -> Option<Pixels> {
    let (width, height, mut rgba) = beebeeb_engine::app::viewer_api::picture_at_half(bytes, max_side)?;
    let pixels = Pixels::new();
    pixels.set(width, height, std::mem::take(&mut *rgba));
    Some(pixels)
}

/// [`decode`] with the reason there is no picture: the bytes are here, and this says why nothing was made of them.
/// `name`: the photo's, which says what camera's RAW it is (a Mac's decoder asks for that).
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
fn decode_why(bytes: &[u8], name: &str) -> Result<Pixels, Unshowable> {
    use zeroize::Zeroize;
    // A HEIC or a RAW is decoded by a confined helper, never in this process. The media helper reads neither on a Mac:
    // ImageIO in the Office service does (at most 3,840 a side).
    #[cfg(target_os = "macos")]
    match HelperPicture::of_bytes(bytes) {
        Some(HelperPicture::Heif) => return decode_heic_why(bytes, 3840),
        Some(HelperPicture::Raw) if HelperPicture::of_name(name) == Some(HelperPicture::Raw) => {
            // Busy, stopped or closed by a lock may be asked again; a file this Mac does not read is not.
            let mut made = super::media::mac_picture_why(bytes, name).map_err(|why| Unshowable {
                word: why.word(),
                always: !why.may_pass(),
            })?;
            let pixels = Pixels::new();
            pixels.set(made.width, made.height, std::mem::take(&mut *made.rgba));
            return Ok(pixels);
        }
        _ => {}
    }
    if HelperPicture::of_bytes(bytes).is_some() {
        return super::media::helper_pixels(bytes).map_err(|why| {
            use super::media::ImageRefusal;
            match why {
                ImageRefusal::NoDecoder => Unshowable {
                    word: "service",
                    always: true,
                },
                ImageRefusal::TooLarge => Unshowable {
                    word: "large",
                    always: true,
                },
                ImageRefusal::Unsupported => Unshowable {
                    word: "unsupported",
                    always: true,
                },
                ImageRefusal::Damaged => Unshowable {
                    word: "unreadable",
                    always: true,
                },
            }
        });
    }
    match viewer_picture::check(bytes) {
        // Far larger than any window: from half its size, for a quarter of the memory, as the viewer of Files draws it.
        Ok(declared) if declared.drawn_at_half() => {
            if let Some(pixels) = halved(bytes, viewer_picture::SIDE_MAX) {
                return Ok(pixels);
            }
        }
        Ok(_) => {}
        Err(viewer_picture::Refused::NotAPicture) => {
            return Err(Unshowable {
                word: "unsupported",
                always: true,
            });
        }
        Err(viewer_picture::Refused::TooBig(declared)) => {
            if viewer_picture::only_at_half(bytes, declared)
                && let Some(pixels) = halved(bytes, viewer_picture::HALVED_SIDE_MAX)
            {
                return Ok(pixels);
            }
            return Err(Unshowable {
                word: "large",
                always: true,
            });
        }
    }
    let mut encoded: Arc<[u8]> = Arc::from(bytes);
    let image = decoders().load(encoded.clone());
    let decoded = image.wait().ok().map(|[width, height]| {
        let pixels = image.pixels().clone();
        for _ in 0..2_000 {
            if pixels.size() == (width, height) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        pixels
    });
    for _ in 0..2_000 {
        if let Some(copy) = Arc::get_mut(&mut encoded) {
            copy.zeroize();
            return decoded.ok_or(Unshowable {
                word: "unreadable",
                always: true,
            });
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    log("photos: a decoder kept the original's bytes");
    decoded.ok_or(Unshowable {
        word: "unreadable",
        always: true,
    })
}

/// The words on the stage of a photo whose original this Mac downloaded and made no picture of: the HEIC and RAW
/// sentences where the format is one of those (they name the format and say what is shown instead), else the one of any
/// other format.
fn original_refused_for_unshowable(name: &str) -> &'static str {
    match HelperPicture::of_name(name) {
        Some(HelperPicture::Heif) => crate::frames::viewers::refusal_text::HEIC_WORDS,
        Some(HelperPicture::Raw) => crate::frames::viewers::refusal_text::RAW_WORDS,
        None => concat!(
            "This photo can\u{2019}t be shown at full size on ",
            beebeeb_engine::device_word!(),
            ". This is the preview."
        ),
    }
}

/// The word of the log for a download that did not come: what the engine said, in the few words a person's trouble comes to.
fn download_word(error: beebeeb_engine::app::viewer_api::OpenFileError) -> &'static str {
    use beebeeb_engine::app::viewer_api::OpenFileError as E;
    match error {
        E::Offline => "offline",
        E::NotSignedIn | E::SessionEnded | E::NotYours => "session",
        E::NotFound | E::NoAccess | E::NothingSynced => "refused",
        E::TooLarge { .. } | E::OverLimit => "large",
        E::ChangedWhileOpening => "changed",
        E::Cancelled => "cancelled",
        E::CopyNotReadable | E::Failed => "failed",
    }
}

/// The original's bytes: the copy this Mac holds when it is wholly here and is the version Beebeeb has (Finder's, or what
/// this run opened: nothing is downloaded for it), else downloaded and decrypted in memory. A worker's.
fn original_bytes<C: CredentialStores>(
    engine: &Engine<C>,
    session: SessionGeneration,
    file_id: &str,
    progress: &(dyn Fn(u64, u64) + Send + Sync + 'static),
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(zeroize::Zeroizing<Vec<u8>>, BytesFrom), OriginalFailed> {
    use beebeeb_engine::app::viewer_api::LocalCopy;
    match engine.open_local_copy_in_memory(file_id, ORIGINAL_MAX, cancel) {
        Ok(LocalCopy::Opened(copy)) if copy.session == session => return Ok((copy.bytes, BytesFrom::ThisMac)),
        // Another session's: nothing of it is shown.
        Ok(LocalCopy::Opened(_)) => return Err(OriginalFailed::Download("session")),
        // Not wholly here (or not the version Beebeeb has): the download is the way.
        Ok(LocalCopy::NotHere | LocalCopy::Behind) => {}
        Err(error) => return Err(OriginalFailed::Download(download_word(error))),
    }
    let opened = engine
        .open_file_in_memory(file_id, ORIGINAL_MAX, progress, cancel)
        .map_err(|error| OriginalFailed::Download(download_word(error)))?;
    if opened.session != session {
        return Err(OriginalFailed::Download("session"));
    }
    Ok((opened.bytes, BytesFrom::Download))
}

/// What the original's worker came to once the bytes are in hand (or are not): the picture made of them, or what failed.
/// The bytes are wiped when this returns.
fn show_original_bytes(
    got: Result<(zeroize::Zeroizing<Vec<u8>>, BytesFrom), OriginalFailed>,
    name: &str,
    cancel: &std::sync::atomic::AtomicBool,
    began: Instant,
) -> OriginalOutcome {
    let (bytes, from) = match got {
        Ok(got) => got,
        Err(failed) => return OriginalOutcome::failed(failed, None, 0, began),
    };
    let count = bytes.len();
    if cancel.load(Ordering::SeqCst) {
        return OriginalOutcome::failed(OriginalFailed::Download("cancelled"), Some(from), count, began);
    }
    match decode_why(&bytes, name) {
        Ok(pixels) => OriginalOutcome {
            result: Ok(pixels),
            from: Some(from),
            bytes: count,
            ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
        },
        Err(why) => OriginalOutcome::failed(OriginalFailed::CannotShow(why), Some(from), count, began),
    }
}

/// The one line of an Original's outcome, on stderr and in the log file: shown (from where, how many bytes, how long) or
/// failed (the stage: the download, or the show of bytes that are here; and the word of why). Words and counts only:
/// never a name, an id or a path.
fn say_original(result: &Result<Pixels, OriginalFailed>, from: Option<BytesFrom>, bytes: usize, ms: u64) {
    match result {
        Ok(_) => {
            let source = from.map_or("download", BytesFrom::word);
            log(format!("photos: original: shown source={source} bytes={bytes} ms={ms}"));
            tracing::info!(source, bytes, ms, "photos: original shown");
        }
        Err(OriginalFailed::Download(why)) => {
            log(format!("photos: original: failed stage=download why={why} ms={ms}"));
            tracing::warn!(why = *why, ms, "photos: original failed in the download");
        }
        Err(OriginalFailed::CannotShow(Unshowable { word, always })) => {
            let source = from.map_or("download", BytesFrom::word);
            log(format!(
                "photos: original: failed stage=show why={word} source={source} bytes={bytes} ms={ms} again={}",
                if *always { "no" } else { "maybe" }
            ));
            tracing::warn!(why = *word, source, bytes, ms, "photos: original failed in the show");
        }
    }
}

/// The line of an original that was already decoded and held: shown again with nothing read.
fn say_original_held() {
    log(format!(
        "photos: original: shown source={} bytes=0 ms=0",
        BytesFrom::Held.word()
    ));
    tracing::info!(
        source = BytesFrom::Held.word(),
        bytes = 0,
        ms = 0,
        "photos: original shown"
    );
}

/// One Keep for the worker: the file, what was asked and the stamp of the press.
struct KeepJob {
    file_id: String,
    keep: bool,
    pressed: Stamp,
    #[cfg(test)]
    says: Option<Result<(), ()>>,
}

/// What a draw was last handed of Photo sources' folders and the backup line. `photos_folders.rs` reads both on
/// workers of its own, which only wake the window: `pump` looks again for a while and says when one moved.
#[derive(Default)]
struct Lines {
    /// When a draw or a read of the library last asked for them.
    asked_at: Option<Instant>,
    /// `None`: never drawn in this session.
    backup: Option<Option<BackupStatus>>,
    folders: Option<Vec<Folder>>,
}

/// Photos on the real engine. See the module's doc.
pub struct EnginePhotos<C: CredentialStores> {
    engine: Arc<Engine<C>>,
    thumbs: Arc<EngineThumbStore<C>>,
    trash: TrashCalls<C>,
    answers: mpsc::Sender<Answer>,
    inbox: mpsc::Receiver<Answer>,
    /// The session and account the last look saw: when they move, everything held goes.
    seen: Option<Stamp>,
    library: Option<Library>,
    /// What the view draws while there is no library.
    loaded: Loaded,
    /// When the last read was answered with a library (a failure never stamps it).
    read_at: Option<Instant>,
    /// The read on its way, by number.
    reading: Option<u64>,
    reads: u64,
    /// A read was asked for while one was on its way: start it when that one lands.
    again: bool,
    /// The Photos section was opened in this session: a change elsewhere is worth a read.
    asked: bool,
    /// A read with a number up to this began before a change was answered: its library is not taken.
    stale_up_to: u64,
    /// The numbers handed out, by file id. A number is never handed out twice (`next_id` only grows).
    numbers: HashMap<String, PhotoId>,
    next_id: u64,
    /// The devices seen in this session, in the order they were first seen (a place never moves), and whether
    /// each shows.
    devices: Vec<(String, bool)>,
    /// The photos this source moved to Trash in this session, as they were: what Undo puts back.
    gone: HashMap<String, LibraryPhoto>,
    /// Moved to Trash by this source and still listed by the local state (it follows later): left out of a read
    /// until one no longer lists them.
    hidden: HashSet<String>,
    /// The photos Beebeeb put back: added to a read that does not list them yet.
    back: HashMap<String, LibraryPhoto>,
    /// The files a Keep is on its way for, each with the session of its press.
    keeping: HashMap<String, SessionGeneration>,
    /// The one worker that does the Keeps, in the order they were pressed (started at the first press).
    keep_jobs: Option<mpsc::Sender<KeepJob>>,
    /// How many Keep workers were started (a selection of many is ONE).
    #[cfg(test)]
    keep_workers: usize,
    /// The photos a move to Trash was pressed for, as they were at the press: what Undo names even when a library
    /// read in between no longer lists one. Dropped as the answer comes.
    offered: HashMap<String, LibraryPhoto>,
    /// The original of the open photo: downloading or held (`download_original`).
    original: Option<OriginalJob>,
    original_answers: Vec<OriginalAnswer>,
    originals: u64,
    /// Tests only: what the next original's download answers.
    #[cfg(test)]
    fetch_says: Option<FakeFetch>,
    /// dm-159: the stored preview of the open photo, and the upgrades of lower ones (dm-160 declares, dm-162 fills).
    preview: Mutex<Option<StoredView>>,
    previews: std::sync::atomic::AtomicU64,
    /// The server's preview facts of the account's media, kept for a minute.
    states: Arc<Mutex<StatesHeld>>,
    upgrades: Arc<dyn PreviewUpgrades + Send + Sync>,
    /// Tests only: what the next look answers in the engine's place.
    #[cfg(test)]
    look_says: Mutex<Option<Looked>>,
    /// What the changes did and the window has not taken yet.
    answered: Vec<Answered>,
    /// Something changed outside an answer: the next pump says so.
    dirty: bool,
    /// Tests only: what the next Keep answers in the engine's place (this PC's sync folder is not a test's to set).
    #[cfg(test)]
    keep_says: Option<Result<(), ()>>,
    /// `photos_folders.rs`: what it keeps between a press and its answer: the held folder list and the calls on their way.
    photos_folders: photos_folders::PhotoFolderCalls,
    lines: Mutex<Lines>,
    /// Photos is on screen: only then is a finished read of the library followed by a look at the lines.
    shown: bool,
    /// Reads numbered up to this may follow a change of Photo sources' folders: the window is told even when the
    /// photos are the same.
    folder_reads: u64,
    /// The counts the last "dates" line said (taken, modified): the line is written again only when they change.
    dates_logged: Option<(usize, usize)>,
    /// The photos whose original this Mac downloaded and made no picture of, in a way that is the same on every ask
    /// (this session): `original_refused` says so for them before anything is downloaded or decoded again.
    unshowable: HashSet<String>,
}

impl<C: CredentialStores> EnginePhotos<C> {
    /// Starts no thread and reads nothing.
    pub fn new(engine: Arc<Engine<C>>, thumbs: Arc<EngineThumbStore<C>>) -> Self {
        let (answers, inbox) = mpsc::channel();
        let upgrades = Arc::new(Upgrader::new(
            Arc::new(EngineUpgrades(engine.clone())),
            Arc::new(HostDecoder),
        ));
        Self {
            trash: TrashCalls::new(engine.clone()),
            engine,
            thumbs,
            answers,
            inbox,
            seen: None,
            library: None,
            loaded: Loaded::SignedOut,
            read_at: None,
            reading: None,
            reads: 0,
            again: false,
            asked: false,
            stale_up_to: 0,
            numbers: HashMap::new(),
            next_id: 1,
            devices: Vec::new(),
            gone: HashMap::new(),
            hidden: HashSet::new(),
            back: HashMap::new(),
            keeping: HashMap::new(),
            keep_jobs: None,
            #[cfg(test)]
            keep_workers: 0,
            original: None,
            original_answers: Vec::new(),
            originals: 0,
            #[cfg(test)]
            fetch_says: None,
            preview: Mutex::new(None),
            previews: std::sync::atomic::AtomicU64::new(0),
            states: Arc::new(Mutex::new(None)),
            // dm-162's job: one at a time, on its own thread, for the signed-in session.
            upgrades,
            #[cfg(test)]
            look_says: Mutex::new(None),
            offered: HashMap::new(),
            answered: Vec::new(),
            dirty: false,
            #[cfg(test)]
            keep_says: None,
            photos_folders: Default::default(),
            lines: Mutex::new(Lines::default()),
            shown: false,
            folder_reads: 0,
            dates_logged: None,
            unshowable: HashSet::new(),
        }
    }

    /// The one line about the dates: how many photos are dated by when they were taken and how many by their modified
    /// time standing in. Counts only, and again only when they change (this runs at every library read).
    fn log_date_sources(&mut self, photos: &[LibraryPhoto]) {
        let taken = photos.iter().filter(|photo| photo.date_is_taken()).count();
        let counts = (taken, photos.len() - taken);
        if self.dates_logged != Some(counts) {
            self.dates_logged = Some(counts);
            log(format!("photos: dates: taken={} modified={}", counts.0, counts.1));
            tracing::info!(taken = counts.0, modified = counts.1, "photos: dates");
        }
    }

    /// The upgrades of lower previews (dm-162's; until then none starts).
    #[allow(dead_code)] // tests and other hosts hand their own
    pub fn with_upgrades(mut self, upgrades: Arc<dyn PreviewUpgrades + Send + Sync>) -> Self {
        self.upgrades = upgrades;
        self
    }

    /// Starts the look at the stored preview of `view`'s photo on a worker of its own; the answer arrives through
    /// `pump`. Never waits.
    fn start_look(&self, view: &mut StoredView) {
        let number = self.previews.fetch_add(1, Ordering::SeqCst) + 1;
        view.loading = Some(number);
        view.look_started = Instant::now();
        view.asked = true;
        let (engine, answers, states) = (self.engine.clone(), self.answers.clone(), self.states.clone());
        let (file_id, session) = (view.file_id.clone(), view.stamp.0);
        #[cfg(test)]
        let fake = self.look_says.lock().unwrap_or_else(PoisonError::into_inner).take();
        let started = std::thread::Builder::new()
            .name("photos-preview".into())
            .spawn(move || {
                let looked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    #[cfg(test)]
                    if let Some(fake) = fake {
                        return fake;
                    }
                    look_at(&engine, session, &file_id, &states, |pixels, words| {
                        let _ = answers.send(Answer::PreviewKept(number, file_id.clone(), pixels, words));
                        engine.wake_host();
                    })
                }))
                .unwrap_or(Looked {
                    verdict: Verdict::Unknown,
                    stored: None,
                    setting: None,
                    failed: true,
                });
                let _ = answers.send(Answer::Preview(number, file_id, Box::new(looked)));
                engine.wake_host();
            });
        if started.is_err() {
            log("photos: could not start the worker");
            view.loading = None;
        }
    }

    /// The decoded stored preview of the open photo `id`, once it is here; asks for it the first time the photo is
    /// drawn open (a worker; nothing waits).
    fn stored_preview(&self, id: PhotoId) -> Option<Pixels> {
        let photo = self.file_of(id)?;
        if photo.video || !self.engine.has_session() {
            return None;
        }
        let stamp = stamp(&self.engine);
        let mut hold = self.preview.lock().unwrap_or_else(PoisonError::into_inner);
        if !hold
            .as_ref()
            .is_some_and(|view| view.file_id == photo.id && view.stamp == stamp)
        {
            if let Some(old) = hold.as_mut().filter(|old| old.first.is_some()) {
                old.log_open();
            }
            *hold = Some(StoredView {
                file_id: photo.id.clone(),
                stamp,
                loading: None,
                look_started: Instant::now(),
                asked: false,
                pixels: None,
                words: String::new(),
                verdict: Verdict::Unknown,
                setting: None,
                making: false,
                tried: false,
                failed: false,
                last_seen: Instant::now(),
                first: None,
                last: None,
                logged: false,
                chip_logged: false,
            });
        }
        let view = hold.as_mut()?;
        // dm-172: a look that was refused is asked again when the photo is opened again, not never.
        if view.failed && view.loading.is_none() && view.last_seen.elapsed() > REOPEN_GAP {
            view.failed = false;
            view.asked = false;
            view.logged = false;
            view.first = None;
        }
        view.last_seen = Instant::now();
        if !view.asked {
            self.start_look(view);
        }
        view.pixels.clone()
    }

    /// dm-172: the open photo's picture and what the chip says of it. The stored preview once it is decoded, else
    /// the large thumbnail, else the medium one uncropped (asked at once, so a refused or late large never leaves
    /// the stage empty), else (win-14) the grid's or the filmstrip's thumbnail that is held already, so the stage
    /// shows a picture at the first draw; each replaces the last when it arrives. The large and medium asks are the
    /// open photo's: they go before the grid's tiles. The chip: "Loading preview" while the stored preview
    /// or the large one is on its way, "Thumbnail" when only the medium one could be had, the stored preview's size
    /// and format once it shows; empty (the chip's "Preview") over the large thumbnail alone.
    fn preview_picture(&self, id: PhotoId) -> (Option<Pixels>, String) {
        let Some(photo) = self.file_of(id) else {
            return (None, String::new());
        };
        let (picture, shown) = if let Some(stored) = self.stored_preview(id) {
            (Some(stored), Some(Shown::Stored))
        } else if let Some(large) = self.thumbs.open_picture(&photo.id, ThumbCut::Whole) {
            (Some(large), Some(Shown::Large))
        } else if let Some(medium) = self.thumbs.open_picture(&photo.id, ThumbCut::WholeMedium) {
            (Some(medium), Some(Shown::Medium))
        } else if let Some(small) = self
            .thumbs
            .held(&photo.id, ThumbCut::SquareLarge)
            .or_else(|| self.thumbs.held(&photo.id, ThumbCut::Square))
            .or_else(|| self.thumbs.held(&photo.id, ThumbCut::Strip))
        {
            (Some(small), Some(Shown::Small))
        } else {
            (None, None)
        };
        // dm-225: this photo's own asks, not the whole queue (the grid and prefetch fill it for minutes).
        let on_its_way = self.thumbs.busy_for(&photo.id);
        let mut hold = self.preview.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(view) = hold
            .as_mut()
            .filter(|view| view.file_id == photo.id && view.stamp == stamp(&self.engine) && self.engine.has_session())
        else {
            return (picture, String::new());
        };
        if shown.is_some() {
            view.first = view.first.or(shown);
            view.last = shown;
        }
        let looking = view.looking();
        let original_held = self.original(id).is_some();
        // win-14: this photo's own pictures are waited for as long as one is on its way, with no cut-off: the
        // original opens by itself only once none is (a wish no draw repeats dies after `WISH_LIVES`, a failed
        // fetch owes one redraw only, so this ends).
        let waiting = on_its_way;
        let words = if shown == Some(Shown::Stored) {
            view.words.clone()
        } else {
            chip_label(shown, looking, waiting, original_held)
        };
        if words == "Loading preview" && !std::mem::replace(&mut view.chip_logged, true) {
            log(format!(
                "photos: chip loading: look_asked={} look_in_flight={} look_failed={} busy_for={} store_hit={} large={} medium={} setting_enabled={} setting_px={} verdict={} original_held={}",
                view.asked,
                view.loading.is_some(),
                view.failed,
                on_its_way,
                shown == Some(Shown::Stored),
                self.thumbs.held(&photo.id, ThumbCut::Whole).is_some(),
                self.thumbs.held(&photo.id, ThumbCut::WholeMedium).is_some(),
                view.setting.as_ref().map_or("unknown".to_string(), |s| s.enabled.to_string()),
                view.setting.as_ref().map_or(0, |s| s.px),
                view.verdict.kind(),
                original_held,
            ));
        }
        if !looking && (shown == Some(Shown::Stored) || !on_its_way) {
            view.log_open();
        }
        (picture, words)
    }

    /// The preview view of the open photo `id`, if it is the one held for this session.
    fn view_of<R>(&self, id: PhotoId, read: impl FnOnce(&StoredView) -> R) -> Option<R> {
        let photo = self.file_of(id)?;
        if !self.engine.has_session() {
            return None;
        }
        let stamp = stamp(&self.engine);
        let hold = self.preview.lock().unwrap_or_else(PoisonError::into_inner);
        hold.as_ref()
            .filter(|view| view.file_id == photo.id && view.stamp == stamp)
            .map(read)
    }

    /// The session or the account is not the one the last look saw: nothing of the earlier one is kept.
    fn look(&mut self, now: &Stamp) {
        if self.seen.as_ref() == Some(now) {
            return;
        }
        self.seen = Some(now.clone());
        self.drop_everything();
    }

    fn drop_everything(&mut self) {
        self.library = None;
        self.loaded = if self.engine.has_session() {
            Loaded::Loading
        } else {
            Loaded::SignedOut
        };
        self.read_at = None;
        self.reading = None;
        self.again = false;
        self.asked = false;
        self.stale_up_to = self.reads;
        // The numbers go; `next_id` stays, so none of them is ever handed out again.
        self.numbers.clear();
        self.devices.clear();
        self.gone.clear();
        self.hidden.clear();
        self.back.clear();
        self.keeping.clear();
        *self.preview.get_mut().unwrap_or_else(PoisonError::into_inner) = None;
        *self.states.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.end_original();
        self.unshowable.clear();
        *self.lines.get_mut().unwrap_or_else(PoisonError::into_inner) = Lines::default();
        self.original_answers.clear();
        self.offered.clear();
        self.answered.clear();
        self.thumbs.forget();
        self.dirty = true;
    }

    /// The library, if it is the session's that is in memory now.
    fn current(&self) -> Option<&Library> {
        self.library
            .as_ref()
            .filter(|library| self.engine.has_session() && library.session == self.engine.session_turn())
    }

    fn days_of(&self, device: Option<usize>) -> Option<&Vec<DayOf>> {
        let library = self.current()?;
        match device {
            None => Some(&library.all),
            Some(place) => library.by_device.get(place),
        }
    }

    /// The file id behind a number, in the library that is here.
    fn file_of(&self, id: PhotoId) -> Option<&LibraryPhoto> {
        let library = self.current()?;
        library.photos.get(*library.place.get(&id)?)
    }

    fn number_of(&mut self, file_id: &str) -> PhotoId {
        if let Some(id) = self.numbers.get(file_id) {
            return *id;
        }
        let id = PhotoId(self.next_id);
        self.next_id += 1;
        self.numbers.insert(file_id.to_string(), id);
        id
    }

    /// Starts a read, or notes that one is wanted when the one on its way lands.
    fn read(&mut self) {
        if self.reading.is_some() {
            self.again = true;
            return;
        }
        let pressed = stamp(&self.engine);
        self.look(&pressed);
        if !self.engine.has_session() {
            self.loaded = Loaded::SignedOut;
            return;
        }
        self.reads += 1;
        let number = self.reads;
        let (engine, answers) = (self.engine.clone(), self.answers.clone());
        let started = std::thread::Builder::new().name("photos-read".into()).spawn(move || {
            let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                engine.photos_library().map(|library| (library.session, library.photos))
            }))
            .unwrap_or(Err(LocalStateRefused::Unreadable));
            let _ = answers.send(Answer::Read(number, pressed, read));
            engine.wake_host();
        });
        if started.is_err() {
            log("photos: could not start the read");
            self.loaded = Loaded::Failed;
            return;
        }
        self.reading = Some(number);
        if self.library.is_none() {
            self.loaded = Loaded::Loading;
        }
    }

    /// Takes what a read answered in: the local state follows a move to Trash and its Undo only later, so what
    /// this source moved to Trash is left out while the local state still lists it, and what Beebeeb put back is
    /// added while the local state does not list it yet.
    fn take_read(&mut self, session: SessionGeneration, mut photos: Vec<LibraryPhoto>) {
        // The local state caught up with these: from now on it alone says whether they are there.
        self.hidden.retain(|id| photos.iter().any(|photo| photo.id == *id));
        self.back.retain(|id, _| !photos.iter().any(|photo| photo.id == *id));
        photos.retain(|photo| !self.hidden.contains(&photo.id));
        photos.extend(self.back.values().cloned());
        // A file that changed since the last read: its pictures are the earlier version's.
        if let Some(before) = &self.library {
            let was: HashMap<&str, (i64, i64, u64)> = before
                .photos
                .iter()
                .map(|photo| (photo.id.as_str(), (photo.modified_at, photo.versions, photo.bytes)))
                .collect();
            for photo in &photos {
                if was
                    .get(photo.id.as_str())
                    .is_some_and(|was| *was != (photo.modified_at, photo.versions, photo.bytes))
                {
                    self.thumbs.drop_file(&photo.id);
                    // Its original held decoded is the earlier version's too: pressing Original again reads it anew.
                    if let Some(job) = self.original.take_if(|job| job.file_id == photo.id) {
                        job.cancel.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
        self.take_in(session, photos);
        if self.asked {
            self.start_fill();
        } else if let Some(library) = &self.library {
            // Read before anybody opened Photos: the pictures of its first screen that are kept on this PC are read now, the
            // others are put in the store behind the screen (at most `AHEAD`, about 4 MB). The rest of the library waits for
            // the person.
            let newest: Vec<String> =
                library.shown.iter().take(AHEAD).map(|place| library.photos[*place].id.clone()).collect();
            for id in &newest {
                if self.engine.picture_is_stored_for(library.session, id, PictureSlot::Medium) {
                    self.thumbs.picture(id, ThumbCut::Square);
                }
            }
            super::thumbs::prefetch::start_first(self.engine.clone(), library.session, newest);
        }
    }

    /// Starts the background fill (dm-156) over the library that is here, newest first. The same library as the pass
    /// that finished: no new pass (a read follows every sync check). The mark is read off the rows as they are: nothing
    /// is copied unless a pass is to start.
    fn start_fill(&self) {
        use super::thumbs::prefetch;
        let Some(library) = &self.library else { return };
        let mark = prefetch::library_mark(library.photos.iter().map(|p| (&p.id, p.modified_at, p.versions, p.bytes)));
        if !prefetch::wanted(library.session, mark) {
            return;
        }
        let order = library.photos.iter().map(|p| prefetch::FillPhoto { id: p.id.clone(), video: p.video }).collect();
        // The fill yields to the tiles on screen. Weak: the fill does not keep the store.
        let thumbs = Arc::downgrade(&self.thumbs);
        prefetch::start(self.engine.clone(), library.session, order, mark, move || {
            thumbs.upgrade().is_some_and(|thumbs| thumbs.asking())
        });
    }

    /// Takes `photos` in as the library of `session`, and cuts the days once. The library that is held already (the
    /// same photos, session, devices and date) stays as it is and asks for no redraw.
    fn take_in(&mut self, session: SessionGeneration, mut photos: Vec<LibraryPhoto>) {
        // A photo stands in the library once, whatever a read and an answer of a change each say of it.
        let mut once = HashSet::with_capacity(photos.len());
        photos.retain(|photo| once.insert(photo.id.clone()));
        drop(once);
        // One whose day is not known comes after all the others, those of before 1970 too.
        photos.sort_by(|a, b| {
            (is_dated(b), b.date())
                .cmp(&(is_dated(a), a.date()))
                .then_with(|| (&a.folders, &a.name).cmp(&(&b.folders, &b.name)))
        });
        self.log_date_sources(&photos);
        let today = Local::now().date_naive();
        let known = self.devices.len();
        for photo in &photos {
            if let Some(device) = &photo.device
                && !self.devices.iter().any(|(name, _)| name == device)
            {
                self.devices.push((device.clone(), true));
            }
        }
        if self.devices.len() == known
            && self.loaded == Loaded::Ready
            && self
                .library
                .as_ref()
                .is_some_and(|held| held.session == session && held.day == today && held.photos == photos)
        {
            return;
        }
        let ids: Vec<PhotoId> = photos.iter().map(|photo| self.number_of(&photo.id)).collect();
        self.library = Some(group(session, photos, ids, &self.devices, today));
        self.loaded = Loaded::Ready;
        self.dirty = true;
    }

    /// `true`: the folders or the backup line are not what a draw was last handed (never while Photos is not on
    /// screen: opening it draws, and asks for both). `read_again`: the library was
    /// just read; when it is the same, no redraw follows that would ask for these lines again. Looks only for
    /// [`FRESH_FOR`] after they were asked for, so an idle window does not keep reading them.
    fn lines_moved(&mut self, read_again: bool) -> bool {
        if !self.shown || !self.engine.has_session() {
            return false;
        }
        let mut lines = std::mem::take(self.lines.get_mut().unwrap_or_else(PoisonError::into_inner));
        if read_again {
            lines.asked_at = Some(Instant::now());
        }
        let mut moved = false;
        if lines.asked_at.is_some_and(|at| at.elapsed() < FRESH_FOR) {
            if let Some(held) = lines.backup.as_mut() {
                let now = self.photos_folders_backup_status();
                moved |= *held != now;
                *held = now;
            }
            if let Some(held) = lines.folders.as_mut() {
                let now = self.photos_folders_folders();
                moved |= *held != now;
                *held = now;
            }
        }
        *self.lines.get_mut().unwrap_or_else(PoisonError::into_inner) = lines;
        moved
    }

    /// A change of Photo sources' folders was sent when `reads` moved past `before`.
    fn note_folder_change(&mut self, before: u64) {
        if self.reads != before {
            self.folder_reads = self.reads;
        }
    }

    /// The days again, from the library that is here (a device was shown or hidden, a photo left or came back).
    fn regroup(&mut self) {
        if let Some(library) = self.library.take() {
            self.library = Some(group(
                library.session,
                library.photos,
                library.ids,
                &self.devices,
                Local::now().date_naive(),
            ));
            self.dirty = true;
        }
    }

    /// dm-223: the chip is redrawn once when the wait on a look that has not answered runs out.
    fn look_wait_ended(&mut self) {
        let hold = self.preview.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(view) = hold.as_ref()
            && view.loading.is_some()
            && view.asked
            && view.look_started.elapsed() >= LOOK_WAIT
            && view.look_started.elapsed() < LOOK_WAIT + Duration::from_secs(1)
        {
            self.dirty = true;
        }
    }

    /// dm-159: what the looks at the stored preview found goes onto the open photo's view; a lower preview of an own
    /// photo whose original is on this PC is upgraded by itself, once; an upgrade that is Done is looked at again (the
    /// new preview replaces the picture when it is decoded, never before: no flash).
    fn take_preview_answers(&mut self, arrived: Vec<(u64, String, Box<Looked>)>) {
        let now = stamp(&self.engine);
        let mut changed = false;
        {
            let mut hold = self.preview.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(view) = hold.as_mut() else { return };
            if !self.engine.has_session() || view.stamp != now {
                *hold = None;
                return;
            }
            let mut started_now = false;
            for (number, file_id, looked) in arrived {
                if view.loading != Some(number) || view.file_id != file_id {
                    continue;
                }
                view.loading = None;
                changed = true;
                let Looked {
                    verdict,
                    stored,
                    setting,
                    failed,
                } = *looked;
                view.failed = failed;
                if let Some((pixels, words)) = stored {
                    view.pixels = Some(pixels);
                    view.words = words;
                }
                view.verdict = verdict;
                if setting.is_some() {
                    view.setting = setting;
                }
                if let (Verdict::Lower { local: true }, false, false, Some(setting)) = (
                    verdict,
                    view.tried,
                    view.making,
                    view.setting.filter(|setting| setting.enabled),
                ) {
                    view.tried = true;
                    view.making = self.upgrades.start(&view.file_id, setting, UpgradeFrom::LocalCopy);
                    started_now = view.making;
                    changed = true;
                }
            }
            if view.making && view.loading.is_none() && !started_now {
                match self.upgrades.state(&view.file_id) {
                    UpgradeState::Running { .. } => {}
                    UpgradeState::Done => {
                        view.making = false;
                        *self.states.lock().unwrap_or_else(PoisonError::into_inner) = None;
                        self.start_look(view);
                        changed = true;
                    }
                    UpgradeState::Idle | UpgradeState::Failed(_) => {
                        view.making = false;
                        changed = true;
                    }
                }
            }
        }
        self.dirty |= changed;
    }

    /// What the moves to and from Trash answered: the photos Beebeeb moved leave the library, the ones it put back
    /// stand in it again, and the window is told per item.
    fn take_trash_answers(&mut self) {
        for change in self.trash.take() {
            let Change::Trash { action, items } = change else {
                continue;
            };
            let mut said = Vec::new();
            let items_ids: Vec<String> = items.iter().map(|item| item.id.clone()).collect();
            for item in items {
                let Some(id) = self.numbers.get(&item.id).copied() else {
                    continue;
                };
                if item.left.is_none() {
                    if action == Action::Trash {
                        // In the library now, or as it was at the press: a read in between may not list it.
                        let pressed = self.offered.get(&item.id).cloned();
                        let photo = self
                            .library
                            .as_mut()
                            .and_then(|library| {
                                let at = library.photos.iter().position(|photo| photo.id == item.id)?;
                                library.ids.remove(at);
                                Some(library.photos.remove(at))
                            })
                            .or(pressed);
                        if let Some(photo) = photo {
                            self.hidden.insert(item.id.clone());
                            self.back.remove(&item.id);
                            self.gone.insert(item.id.clone(), photo);
                        }
                    } else if let Some(photo) = self.gone.remove(&item.id) {
                        self.hidden.remove(&item.id);
                        // A read may list it already.
                        if let Some(library) = &mut self.library
                            && !library.photos.iter().any(|held| held.id == item.id)
                        {
                            library.photos.push(photo.clone());
                            library.ids.push(id);
                        }
                        self.back.insert(item.id.clone(), photo);
                    }
                }
                said.push((id, item.left.map(left_of)));
            }
            for item in &items_ids {
                self.offered.remove(item);
            }
            // A read that began before this answer may not know of it.
            self.stale_up_to = self.reads;
            if let Some(library) = self.library.take() {
                let session = library.session;
                self.take_in(session, library.photos);
            }
            if !said.is_empty() {
                self.answered.push(if action == Action::Trash {
                    Answered::Trashed(said)
                } else {
                    Answered::Restored(said)
                });
            }
            self.read();
        }
    }

    /// Opens the video `id` in `player` for the press made now. `None`: not a video, no playback on this PC, the
    /// player refused, or the session or the account moved while it opened (the player is then stopped: a late
    /// open under another session is dropped). `between` runs after the open and before that check (tests only).
    fn play_with(
        &mut self,
        id: PhotoId,
        player: PlayerHandle,
        playable: bool,
        open: impl FnOnce(&PlayerHandle, MediaItem) -> Result<(), Refusal>,
        between: impl FnOnce(),
    ) -> Option<PlayerHandle> {
        // The session and account of the press, read before anything else.
        let pressed = stamp(&self.engine);
        self.look(&pressed);
        if !playable || !self.engine.has_session() {
            return None;
        }
        let file = self.file_of(id)?;
        if !file.video {
            return None;
        }
        // The press goes WITH the item: the player opens the video for this session of this account only.
        let item = MediaItem {
            file_id: file.id.clone(),
            kind: KindHint::Video,
            length_ms: u64::from(self.thumbs.length(&file.id).unwrap_or(0)) * 1000,
            press: Press {
                session: pressed.0,
                account: pressed.1.clone(),
            },
        };
        let opened = open(&player, item);
        between();
        if opened.is_err() {
            log("photos: the video could not be opened");
            return None;
        }
        if stamp(&self.engine) != pressed {
            log("photos: the open of an earlier session was dropped");
            player.stop(StopReason::AccountChanged);
            return None;
        }
        Some(player)
    }

    /// The worker of the Keeps: it takes the jobs in order, asks the engine for each under the session of its press
    /// (the engine decides whether that is still the session) and answers each; a panic answers as failed.
    /// Stops the original's download and wipes what is held of it.
    fn end_original(&mut self) {
        if let Some(job) = self.original.take() {
            job.cancel.store(true, Ordering::SeqCst);
        }
    }

    fn start_keep_worker(&mut self) -> Result<mpsc::Sender<KeepJob>, ()> {
        let (jobs, queue) = mpsc::channel::<KeepJob>();
        let (engine, answers) = (self.engine.clone(), self.answers.clone());
        std::thread::Builder::new()
            .name("photos-keep".into())
            .spawn(move || {
                for job in queue {
                    let KeepJob {
                        file_id,
                        keep,
                        pressed,
                        #[cfg(test)]
                        says,
                    } = job;
                    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        #[cfg(test)]
                        if let Some(says) = says {
                            return says;
                        }
                        engine.set_kept_for(pressed.0, &file_id, keep).map_err(|_| ())
                    }))
                    .unwrap_or(Err(()));
                    let _ = answers.send(Answer::Kept(file_id, keep, pressed, done));
                    engine.wake_host();
                }
            })
            .map_err(|_| ())?;
        #[cfg(test)]
        {
            self.keep_workers += 1;
        }
        Ok(jobs)
    }

    fn rows(&self, ids: &[PhotoId]) -> Option<Vec<DriveItem>> {
        ids.iter()
            .map(|id| {
                // In the library, or moved to Trash by this source (Undo).
                let file_id = self.file_of(*id).map(|photo| photo.id.clone()).or_else(|| {
                    self.numbers
                        .iter()
                        .find(|(file_id, number)| *number == id && self.gone.contains_key(*file_id))
                        .map(|(file_id, _)| file_id.clone())
                })?;
                Some(row_of(file_id))
            })
            .collect()
    }
}

/// A row for the Files window's Trash calls, which read its id alone.
fn row_of(id: String) -> DriveItem {
    DriveItem {
        id,
        parent_id: None,
        name: String::new(),
        is_folder: false,
        size: None,
        child_count: None,
        modified_at: String::new(),
        mime: None,
        has_thumbnail: false,
        shared_type: None,
        shared_badges: Vec::new(),
        pc_status: None,
        is_protected: false,
    }
}

fn left_of(why: ActionError) -> Left {
    match why {
        ActionError::Protected => Left::Protected,
        ActionError::SomebodyElses => Left::SomebodyElses,
        ActionError::Offline => Left::Offline,
        ActionError::Unavailable => Left::Unavailable,
        ActionError::InFlight => Left::InFlight,
        ActionError::OwnersTrash => Left::OwnersTrash,
        ActionError::AskFirst => Left::AskFirst,
        ActionError::NotSent | ActionError::OutOfReach => Left::ForGood,
        _ => Left::Failed,
    }
}

fn loaded_of(refused: LocalStateRefused) -> Loaded {
    match refused {
        LocalStateRefused::SessionEnded => Loaded::SessionEnded,
        LocalStateRefused::NothingSynced => Loaded::NothingSynced,
        LocalStateRefused::SignedOut | LocalStateRefused::Locked | LocalStateRefused::SessionChanged => {
            Loaded::SignedOut
        }
        LocalStateRefused::Unreadable => Loaded::Failed,
        refused if refused.not_this_accounts() => Loaded::NotThisAccounts,
        _ => Loaded::Failed,
    }
}

fn local(at: i64) -> DateTime<Local> {
    Local
        .timestamp_opt(at, 0)
        .single()
        .unwrap_or_else(|| Local.timestamp_opt(0, 0).single().unwrap_or_else(Local::now))
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A day's title: "Today", "Yesterday", the weekday within the last week, else "12 October" (with the year when it
/// is not this one).
pub(super) fn day_title(day: NaiveDate, today: NaiveDate) -> String {
    let ago = (today - day).num_days();
    match ago {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => day.format("%A").to_string(),
        _ => {
            let month = MONTHS[day.month0() as usize];
            if day.year() == today.year() {
                format!("{} {month}", day.day())
            } else {
                format!("{} {month} {}", day.day(), day.year())
            }
        }
    }
}

/// Whether the day a photo stands under is known: the day it was taken (before 1970 too), else its row's own time.
fn is_dated(photo: &LibraryPhoto) -> bool {
    photo.date_is_taken() || date_is_known(photo.modified_at)
}

/// The title of the day a photo stands under; one whose date is not known yet comes last, under its own.
fn photo_day(photo: &LibraryPhoto, today: NaiveDate) -> String {
    if is_dated(photo) {
        day_title(local(photo.date()).date_naive(), today)
    } else {
        "Date not known yet".into()
    }
}

/// `places` (newest first) cut into days.
fn days(photos: &[LibraryPhoto], places: impl Iterator<Item = usize>, today: NaiveDate) -> Vec<DayOf> {
    let mut out: Vec<(Option<NaiveDate>, DayOf)> = Vec::new();
    for place in places {
        let day = is_dated(&photos[place]).then(|| local(photos[place].date()).date_naive());
        match out.last_mut() {
            Some((last, of)) if *last == day => of.items.push(place),
            _ => out.push((
                day,
                DayOf {
                    title: photo_day(&photos[place], today),
                    items: vec![place],
                },
            )),
        }
    }
    out.into_iter().map(|(_, of)| of).collect()
}

/// What the photos at these places add up to.
fn add_up(photos: &[LibraryPhoto], days: &[DayOf]) -> Totals {
    let mut totals = Totals::default();
    for place in days.iter().flat_map(|day| &day.items) {
        let photo = &photos[*place];
        if photo.video {
            totals.videos += 1;
        } else {
            totals.photos += 1;
        }
        totals.bytes += photo.bytes;
    }
    totals
}

fn group(
    session: SessionGeneration,
    photos: Vec<LibraryPhoto>,
    ids: Vec<PhotoId>,
    devices: &[(String, bool)],
    today: NaiveDate,
) -> Library {
    let hidden = |photo: &LibraryPhoto| {
        photo
            .device
            .as_ref()
            .is_some_and(|device| devices.iter().any(|(name, shown)| name == device && !shown))
    };
    let shown: Vec<usize> = (0..photos.len()).filter(|&place| !hidden(&photos[place])).collect();
    let all = days(&photos, shown.iter().copied(), today);
    let by_device: Vec<Vec<DayOf>> = devices
        .iter()
        .map(|(name, _)| {
            let of = (0..photos.len()).filter(|&place| photos[place].device.as_deref() == Some(name.as_str()));
            days(&photos, of, today)
        })
        .collect();
    let place = ids.iter().enumerate().map(|(place, id)| (*id, place)).collect();
    let mut seen = HashSet::new();
    let endings = (0..photos.len())
        .filter(|&place| {
            let ending = photos[place].name.rsplit_once('.').map(|(_, ending)| ending.to_ascii_lowercase());
            !photos[place].video && seen.insert(ending)
        })
        .collect();
    Library {
        totals: add_up(&photos, &all),
        device_totals: by_device.iter().map(|days| add_up(&photos, days)).collect(),
        from_files: shown.iter().filter(|place| photos[**place].device.is_none()).count(),
        endings,
        session,
        day: today,
        photos,
        ids,
        place,
        all,
        by_device,
        shown,
    }
}

/// "A, B and C".
fn names(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_string(),
        [most @ .., last] => format!("{} and {last}", most.join(", ")),
    }
}

fn megabytes(bytes: u64) -> String {
    crate::source::format_size(i64::try_from(bytes).unwrap_or(i64::MAX))
}

impl<C: CredentialStores> PhotosSource for EnginePhotos<C> {
    fn wired(&self) -> bool {
        true
    }

    fn answers_later(&self) -> bool {
        true
    }

    fn on_screen(&mut self, shown: bool) {
        self.shown = shown;
    }

    fn loaded(&self) -> Loaded {
        if !self.engine.has_session() {
            return Loaded::SignedOut;
        }
        match self.current() {
            Some(_) => Loaded::Ready,
            // Signed in and nothing read yet for this session (or what was read is an earlier session's).
            None if matches!(self.loaded, Loaded::Ready | Loaded::SignedOut) => Loaded::Loading,
            None => self.loaded,
        }
    }

    fn opened(&mut self) {
        let now = stamp(&self.engine);
        self.look(&now);
        self.asked = true;
        let fresh = self.current().is_some() && self.read_at.is_some_and(|at| at.elapsed() < FRESH_FOR);
        if fresh {
            // Read ahead of this opening: the fill waited for it.
            self.start_fill();
        } else {
            self.read();
        }
    }

    fn ahead(&mut self) {
        let now = stamp(&self.engine);
        self.look(&now);
        if !self.asked {
            self.read();
        }
    }

    fn refresh(&mut self) {
        let now = stamp(&self.engine);
        self.look(&now);
        // Only a library someone looked at in this session is read again; the next opening reads otherwise.
        if self.asked {
            self.read();
        } else {
            self.read_at = None;
        }
    }

    fn outdated(&mut self) {
        self.read_at = None;
    }

    fn forget(&mut self) {
        self.seen = Some(stamp(&self.engine));
        self.drop_everything();
    }

    fn pump(&mut self) -> Pumped {
        let now = stamp(&self.engine);
        self.look(&now);
        let here = self.engine.has_session();
        let mut progress: Option<(u64, u64, u64)> = None;
        let mut preview_arrived = Vec::new();
        let mut read_again = false;
        while let Ok(answer) = self.inbox.try_recv() {
            match answer {
                Answer::OriginalProgress(number, done, total) => {
                    if self
                        .original
                        .as_ref()
                        .is_some_and(|job| job.number == number && job.pixels.is_none())
                    {
                        progress = Some((number, done, total));
                    }
                }
                Answer::PreviewKept(number, file_id, pixels, words) => {
                    let hold = self.preview.get_mut().unwrap_or_else(PoisonError::into_inner);
                    if let Some(view) = hold.as_mut().filter(|view| {
                        view.loading == Some(number)
                            && view.file_id == file_id
                            && view.stamp == now
                            && view.pixels.is_none()
                    }) {
                        view.pixels = Some(pixels);
                        view.words = words;
                        self.dirty = true;
                    }
                }
                Answer::Preview(number, file_id, looked) => preview_arrived.push((number, file_id, looked)),
                Answer::OriginalDone(number, outcome) => {
                    let Some(job) = self.original.as_mut().filter(|job| job.number == number) else {
                        continue;
                    };
                    let id = self.numbers.get(&job.file_id).copied();
                    let OriginalOutcome {
                        result,
                        from,
                        bytes,
                        ms,
                    } = *outcome;
                    // The one line of the outcome: what the person saw, and why. Words and counts only.
                    say_original(&result, from, bytes, ms);
                    match (result, id) {
                        (Ok(pixels), Some(id)) => {
                            job.pixels = Some(pixels);
                            progress = None;
                            self.original_answers.push(OriginalAnswer::Done(id));
                        }
                        (Ok(_), None) => self.original = None,
                        (Err(failed), id) => {
                            let file_id = job.file_id.clone();
                            self.original = None;
                            if let OriginalFailed::CannotShow(Unshowable { always: true, .. }) = failed {
                                // The same on every ask: this photo is not downloaded and decoded again in this session. The stage
                                // says so, with the system's app for it (the notice a format this Mac cannot show has).
                                self.unshowable.insert(file_id);
                            }
                            if let Some(id) = id {
                                self.original_answers.push(match failed {
                                    OriginalFailed::Download(_) => OriginalAnswer::Failed(id),
                                    OriginalFailed::CannotShow(_) => OriginalAnswer::CannotShow(id),
                                });
                            }
                        }
                    }
                }
                Answer::Read(number, pressed, read) => {
                    if self.reading == Some(number) {
                        self.reading = None;
                    }
                    // Only for the session AND the account it was started under, and only while they are here.
                    if !(here && pressed == now) {
                        continue;
                    }
                    if number <= self.folder_reads {
                        self.dirty = true;
                    }
                    match read {
                        // A read that began before a change was answered does not know of it: read again.
                        Ok(_) if number <= self.stale_up_to => self.again = true,
                        Ok((session, photos)) if session == now.0 => {
                            self.take_read(session, photos);
                            read_again = true;
                            self.read_at = Some(Instant::now());
                        }
                        Ok(_) => {}
                        // A failed read never stamps freshness; a library that is here stays.
                        Err(refused) => {
                            if self.library.is_none() {
                                self.loaded = loaded_of(refused);
                                self.dirty = true;
                            }
                        }
                    }
                }
                Answer::Kept(file_id, keep, pressed, done) => {
                    if self.keeping.get(&file_id) == Some(&pressed.0) {
                        self.keeping.remove(&file_id);
                    }
                    if !(here && pressed == now) {
                        log("photos: the answer of an earlier session was dropped");
                        continue;
                    }
                    let Some(id) = self.numbers.get(&file_id).copied() else {
                        continue;
                    };
                    if done.is_ok()
                        && let Some(photo) = self
                            .library
                            .as_mut()
                            .and_then(|library| library.photos.iter_mut().find(|photo| photo.id == file_id))
                    {
                        photo.kept = keep;
                    }
                    self.answered.push(Answered::Kept {
                        id,
                        keep,
                        left: done.err().map(|()| Left::Failed),
                    });
                    self.stale_up_to = self.reads;
                    self.again = true;
                }
            }
        }
        if let Some((number, done, total)) = progress
            && let Some(id) = self
                .original
                .as_ref()
                .filter(|job| job.number == number)
                .and_then(|job| self.numbers.get(&job.file_id).copied())
        {
            self.original_answers.push(OriginalAnswer::Progress { id, done, total });
        }
        self.take_preview_answers(preview_arrived);
        self.look_wait_ended();
        self.take_trash_answers();
        if self.again && self.reading.is_none() {
            self.again = false;
            self.read();
        }
        if self.lines_moved(read_again) {
            self.dirty = true;
        }
        // A photo's thumbnail comes after its row and is no part of it: the library can be the same and a picture new.
        if read_again && self.shown && self.thumbs.ask_again() {
            self.dirty = true;
        }
        let arrived = self.thumbs.take_arrived();
        let dirty = std::mem::take(&mut self.dirty);
        Pumped {
            changed: dirty || arrived,
            only_pictures: arrived && !dirty,
            busy: self.reading.is_some()
                || self
                    .preview
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .is_some_and(|view| view.looking() || view.making)
                || !self.keeping.is_empty()
                || self.thumbs.busy()
                || self.original.as_ref().is_some_and(|job| job.pixels.is_none()),
            answered: std::mem::take(&mut self.answered),
            originals: std::mem::take(&mut self.original_answers),
        }
    }

    fn devices(&self) -> Vec<Device> {
        let Some(library) = self.current() else {
            return Vec::new();
        };
        self.devices
            .iter()
            .enumerate()
            .map(|(place, (name, shown))| {
                let lower = name.to_lowercase();
                Device {
                    kind: if lower.contains("ipad") || lower.contains("tablet") {
                        DeviceKind::Tablet
                    } else {
                        DeviceKind::Phone
                    },
                    photos: library.device_totals.get(place).map_or(0, |of| of.photos + of.videos),
                    name: name.clone(),
                    shown: *shown,
                }
            })
            .collect()
    }

    /// The folders from Files the account added, as the engine last answered (`photos_folders.rs`).
    fn folders(&self) -> Vec<Folder> {
        let folders = self.photos_folders_folders();
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines.asked_at = Some(Instant::now());
        lines.folders = Some(folders.clone());
        folders
    }

    fn folder_refused(&mut self) -> bool {
        self.photos_folders_refused()
    }

    /// The files behind the photos, for Move…: each with its name (the Files window's move reads the id, and the
    /// name for "already used there"). A photo that is not in the library: none for all.
    fn file_items(&self, ids: &[PhotoId]) -> Option<Vec<DriveItem>> {
        ids.iter()
            .map(|id| {
                let photo = self.file_of(*id)?;
                let mut row = row_of(photo.id.clone());
                row.name = photo.name.clone();
                Some(row)
            })
            .collect()
    }

    /// The photo's file in the Beebeeb folder, while sync is on and the engine has a path for it (a device backup
    /// has none). The same check as every hand-over of a file to another app.
    fn kept_path(&self, id: PhotoId) -> Option<std::path::PathBuf> {
        let file_id = self.file_of(id)?.id.clone();
        // As the published view says it: `Engine::is_syncing` waits for a start or a stop that is under way.
        if self.engine.view().start != beebeeb_engine::sync_view::Start::Running {
            return None;
        }
        let root = self.engine.sync_root().ok()?;
        self.engine
            .local_state_for_changes()
            .ok()?
            .with(|db| super::path_the_system_opens(db, &root, &file_id).ok())
            .ok()
            .flatten()
    }

    fn add_folder(&mut self, folder_id: &str) -> bool {
        let before = self.reads;
        let sent = self.photos_folders_add(folder_id);
        self.note_folder_change(before);
        sent
    }

    fn remove_folder(&mut self, source: SourceRef) {
        let before = self.reads;
        self.photos_folders_remove(source);
        self.note_folder_change(before);
    }

    fn set_shown(&mut self, source: SourceRef, shown: bool) {
        let place = match source {
            SourceRef::Device(place) => place,
            // A folder from Files: asked of the engine (`photos_folders.rs`).
            SourceRef::Folder(index) => {
                let before = self.reads;
                self.photos_folders_set_shown(index, shown);
                self.note_folder_change(before);
                return;
            }
        };
        if self.current().is_none() {
            return;
        }
        if let Some(device) = self.devices.get_mut(place) {
            device.1 = shown;
            self.regroup();
        }
    }

    fn totals(&self, device: Option<usize>) -> Totals {
        let Some(library) = self.current() else {
            return Totals::default();
        };
        match device {
            None => library.totals,
            Some(place) => library.device_totals.get(place).copied().unwrap_or_default(),
        }
    }

    /// The newest backup pass of the other devices (`photos_folders.rs`).
    fn backup_status(&self) -> Option<BackupStatus> {
        let status = self.photos_folders_backup_status();
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines.asked_at = Some(Instant::now());
        lines.backup = Some(status.clone());
        status
    }

    fn origin(&self) -> String {
        let Some(library) = self.current() else {
            return String::new();
        };
        let shown: Vec<&str> = self
            .devices
            .iter()
            .filter(|(_, shown)| *shown)
            .map(|(name, _)| name.as_str())
            .collect();
        let others = library.from_files;
        let from_files = match others {
            0 => "none from your other folders".to_string(),
            n => format!("{n} from your other folders"),
        };
        if shown.is_empty() {
            return match others {
                0 => String::new(),
                _ => "Photos and videos from your folders".into(),
            };
        }
        format!("Photos from {} \u{00B7} {from_files}", names(&shown))
    }

    fn days(&self, device: Option<usize>) -> Vec<Day> {
        self.days_of(device)
            .map(|days| {
                days.iter()
                    .map(|day| Day {
                        title: day.title.clone(),
                        len: day.items.len(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn photo(&self, device: Option<usize>, day: usize, index: usize) -> Option<Photo> {
        let library = self.current()?;
        let place = *self.days_of(device)?.get(day)?.items.get(index)?;
        let photo = &library.photos[place];
        Some(Photo {
            id: library.ids[place],
            kind: if photo.video {
                // The length, where a copy on this PC says it.
                Kind::Video(self.thumbs.length(&photo.id).unwrap_or(0))
            } else {
                Kind::Photo
            },
            uploading: photo.uploading,
            bytes: photo.bytes,
        })
    }

    fn every(&self, device: Option<usize>) -> Vec<(PhotoId, u64)> {
        let (Some(library), Some(days)) = (self.current(), self.days_of(device)) else {
            return Vec::new();
        };
        let places = days.iter().flat_map(|day| &day.items);
        places.map(|place| (library.ids[*place], library.photos[*place].bytes)).collect()
    }

    fn holds(&self, id: PhotoId) -> bool {
        self.file_of(id).is_some()
    }

    fn beside(&self, id: PhotoId) -> Vec<String> {
        let (Some(library), Some(photo)) = (self.current(), self.file_of(id)) else {
            return Vec::new();
        };
        let others = library.photos.iter().filter(|other| other.id != photo.id && other.folders == photo.folders);
        others.map(|other| other.name.clone()).collect()
    }

    fn thumbnail(&self, id: PhotoId, shape: Shape) -> Option<Pixels> {
        let photo = self.file_of(id)?;
        let cut = match shape {
            // The other square stands in while this one is cut: no tile goes empty when the number across changes.
            Shape::Square => {
                return self
                    .thumbs
                    .picture(&photo.id, ThumbCut::Square)
                    .or_else(|| self.thumbs.held(&photo.id, ThumbCut::SquareLarge));
            }
            Shape::SquareLarge => {
                return self
                    .thumbs
                    .picture(&photo.id, ThumbCut::SquareLarge)
                    .or_else(|| self.thumbs.held(&photo.id, ThumbCut::Square));
            }
            Shape::Strip => ThumbCut::Strip,
            Shape::Preview => return self.preview_picture(id).0,
        };
        self.thumbs.picture(&photo.id, cut)
    }

    fn older_preview(&self, id: PhotoId) -> Option<OlderPreview> {
        self.view_of(id, |view| match view.verdict {
            Verdict::Another => Some(OlderPreview::Notice),
            Verdict::Lower { .. } if view.making => Some(OlderPreview::Making),
            Verdict::Lower { local: false } => Some(OlderPreview::Make {
                size: px_label(view.setting?.px),
            }),
            _ => None,
        })
        .flatten()
    }

    fn make_preview(&mut self, id: PhotoId) -> bool {
        let mut hold = self.preview.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(photo) = self.file_of(id) else { return false };
        let Some(view) = hold
            .as_mut()
            .filter(|view| view.file_id == photo.id && view.stamp == stamp(&self.engine) && self.engine.has_session())
        else {
            return false;
        };
        let (Verdict::Lower { local: false }, false, Some(setting)) = (
            view.verdict,
            view.making,
            view.setting.filter(|setting| setting.enabled),
        ) else {
            return false;
        };
        view.making = self.upgrades.start(&view.file_id, setting, UpgradeFrom::Download);
        let started = view.making;
        drop(hold);
        if started {
            // The poll watches it from here.
            self.engine.wake_host();
        }
        started
    }

    fn viewing(&self, id: PhotoId) -> Option<Viewing> {
        let library = self.current()?;
        let place = *library.place.get(&id)?;
        let photo = &library.photos[place];
        // The title is the date the photo is grouped under (taken, else the modified time standing in): the same day
        // the grid put it in, never the time a thumbnail or a metadata row was touched.
        let taken = local(photo.date());
        let today = Local::now().date_naive();
        // Its place among what shows; a photo of a hidden device is shown alone.
        let at = library.shown.binary_search(&place).ok();
        let strip = match at {
            Some(at) => {
                let from = at.saturating_sub(STRIP_REACH);
                let to = (at + STRIP_REACH + 1).min(library.shown.len());
                library.shown[from..to]
                    .iter()
                    .map(|other| StripItem {
                        id: library.ids[*other],
                        current: *other == place,
                    })
                    .collect()
            }
            None => vec![StripItem { id, current: true }],
        };
        Some(Viewing {
            id,
            kind: if photo.video {
                Kind::Video(self.thumbs.length(&photo.id).unwrap_or(0))
            } else {
                Kind::Photo
            },
            taken: if is_dated(photo) {
                format!("{} {}", day_title(taken.date_naive(), today), taken.format("%H:%M"))
            } else {
                photo_day(photo, today)
            },
            // A photo outside Backups: it is in the account's own folders.
            device: photo.device.clone().unwrap_or_else(|| "Files".into()),
            name: photo.name.clone(),
            // What the chip says (see `preview_picture`): the stored preview's size and format, or what is happening.
            preview_format: if photo.video {
                String::new()
            } else {
                self.preview_picture(id).1
            },
            original_bytes: photo.bytes,
            position: (
                at.map_or(1, |at| at as u64 + 1),
                at.map_or(1, |_| library.shown.len() as u64),
            ),
            strip,
            played_ms: 0,
        })
    }

    fn details(&self, id: PhotoId) -> Vec<Detail> {
        let Some(photo) = self.file_of(id) else {
            return Vec::new();
        };
        let line = |label, value: String, mono| Detail {
            label,
            value,
            mono,
            // Version history is not bound from Photos: the line says the number and opens nothing.
            opens: false,
        };
        let today = Local::now().date_naive();
        let when = |at: i64| {
            let at = local(at);
            format!("{}, {}", day_title(at.date_naive(), today), at.format("%H:%M"))
        };
        let mut lines = Vec::new();
        // When it was taken, when Beebeeb knows: the date the grid and the title use. A photo no list gave a taken date
        // for has no such line (its modified time dates it, and says so as "Changed").
        if photo.date_is_taken() {
            lines.push(line("Taken", when(photo.date()), true));
        }
        if date_is_known(photo.modified_at) {
            lines.push(line("Changed", when(photo.modified_at), true));
        }
        if let Some(device) = &photo.device {
            lines.push(line("From", device.clone(), false));
        }
        lines.push(line("Size", megabytes(photo.bytes), true));
        if !photo.folders.is_empty() {
            lines.push(line("Where", photo.folders.join(" / "), false));
        }
        lines.push(line(
            "Version history",
            match photo.versions {
                1 => "1 version".into(),
                n => format!("{n} versions"),
            },
            false,
        ));
        lines
    }

    fn kept_offline(&self, id: PhotoId) -> bool {
        self.file_of(id).is_some_and(|photo| photo.kept)
    }

    fn kept_is_here(&self, id: PhotoId) -> bool {
        self.file_of(id)
            .is_some_and(|photo| crate::source_engine::kept_is_here(&photo.id))
    }

    fn keep_offline(&mut self, id: PhotoId, keep: bool) -> Result<(), Left> {
        // The session and account of the press, read before anything else.
        let pressed = stamp(&self.engine);
        self.look(&pressed);
        if !self.engine.has_session() {
            return Err(Left::Unavailable);
        }
        let file_id = self
            .file_of(id)
            .map(|photo| photo.id.clone())
            .ok_or(Left::Unavailable)?;
        if self.keeping.contains_key(&file_id) {
            return Err(Left::InFlight);
        }
        let job = KeepJob {
            file_id: file_id.clone(),
            keep,
            pressed: pressed.clone(),
            #[cfg(test)]
            says: self.keep_says.take(),
        };
        // One worker does every Keep, in the order pressed: a selection of many is one job, not one thread each.
        let mut job = Some(job);
        let mut sent = false;
        for _ in 0..2 {
            if self.keep_jobs.is_none() {
                match self.start_keep_worker() {
                    Ok(jobs) => self.keep_jobs = Some(jobs),
                    Err(()) => break,
                }
            }
            let Some(jobs) = self.keep_jobs.as_ref() else {
                break;
            };
            match jobs.send(job.take().expect("a job that was not sent")) {
                Ok(()) => {
                    sent = true;
                    break;
                }
                // The worker is gone: the next try starts another.
                Err(mpsc::SendError(back)) => {
                    job = Some(back);
                    self.keep_jobs = None;
                }
            }
        }
        if !sent {
            log("photos: could not start the worker");
            return Err(Left::Failed);
        }
        self.keeping.insert(file_id, pressed.0);
        Ok(())
    }

    fn download_original(&mut self, id: PhotoId) -> bool {
        let pressed = stamp(&self.engine);
        self.look(&pressed);
        if !self.engine.has_session() {
            return false;
        }
        let Some(photo) = self.file_of(id) else { return false };
        if photo.video || photo.bytes > ORIGINAL_MAX || self.original_refused(id).is_some() {
            return false;
        }
        let (file_id, name) = (photo.id.clone(), photo.name.clone());
        let session = pressed.0;
        // Pressed again for the photo whose original is already here: shown at once, with nothing read and nothing
        // downloaded a second time (the person went back to the preview and came back). While it is still on its way
        // the press has nothing to add either.
        if let Some(job) = self
            .original
            .as_ref()
            .filter(|job| job.file_id == file_id && job.pressed == pressed)
        {
            if job.pixels.is_some() {
                say_original_held();
                self.original_answers.push(OriginalAnswer::Done(id));
                self.dirty = true;
                self.engine.wake_host();
            }
            return true;
        }
        // One original at a time: the earlier one is stopped and wiped.
        self.end_original();
        self.originals += 1;
        let number = self.originals;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(test)]
        let fake = self.fetch_says.take();
        let (engine, answers, flag, wanted) = (
            self.engine.clone(),
            self.answers.clone(),
            cancel.clone(),
            file_id.clone(),
        );
        let started = std::thread::Builder::new()
            .name("photos-original".into())
            .spawn(move || {
                let began = Instant::now();
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let reply = answers.clone();
                    let progress = move |done: u64, total: u64| {
                        let _ = reply.send(Answer::OriginalProgress(number, done, total));
                        // Not the window's wake on every chunk: the poll takes the latest.
                    };
                    #[cfg(test)]
                    let got = match fake {
                        Some(fake) => fake(&progress, &flag)
                            .map(|bytes| (zeroize::Zeroizing::new(bytes), BytesFrom::Download))
                            .map_err(|()| OriginalFailed::Download("failed")),
                        None => original_bytes(&engine, session, &wanted, &progress, &flag),
                    };
                    #[cfg(not(test))]
                    let got = original_bytes(&engine, session, &wanted, &progress, &flag);
                    show_original_bytes(got, &name, &flag, began)
                }))
                .unwrap_or_else(|_| {
                    // The worker panicked: the bytes, if they came, are gone with it. Asked again, it may pass.
                    OriginalOutcome::failed(
                        OriginalFailed::CannotShow(Unshowable {
                            word: "stopped",
                            always: false,
                        }),
                        None,
                        0,
                        began,
                    )
                });
                let _ = answers.send(Answer::OriginalDone(number, Box::new(outcome)));
                engine.wake_host();
            });
        if started.is_err() {
            log("photos: could not start the worker");
            return false;
        }
        self.original = Some(OriginalJob {
            number,
            file_id,
            pressed,
            cancel,
            pixels: None,
        });
        true
    }

    fn original_refused(&self, id: PhotoId) -> Option<&'static str> {
        let photo = self.file_of(id)?;
        if photo.video {
            return None;
        }
        original_refused_for(&photo.name).or_else(|| {
            // This Mac downloaded it and made no picture of it, the same on every ask: said before anything is downloaded
            // or decoded again, as for a format it has no decoder for.
            self.unshowable
                .contains(&photo.id)
                .then(|| original_refused_for_unshowable(&photo.name))
        })
    }

    fn holds_unshowable(&self) -> bool {
        self.current().is_some_and(|library| {
            library
                .endings
                .iter()
                .any(|place| original_refused_for(&library.photos[*place].name).is_some())
        })
    }

    fn stop_original(&mut self, _id: PhotoId) {
        self.end_original();
    }

    fn original(&self, id: PhotoId) -> Option<Pixels> {
        let job = self.original.as_ref()?;
        let held = job.pixels.as_ref()?;
        (self.numbers.get(&job.file_id) == Some(&id) && self.engine.has_session() && job.pressed == stamp(&self.engine))
            .then(|| held.clone())
    }

    fn can_play_video(&self, id: PhotoId) -> bool {
        playback_here()
            && crate::media::shell_player().is_some()
            && self.engine.has_session()
            && self.file_of(id).is_some_and(|file| file.video)
    }

    fn play_video(&mut self, id: PhotoId) -> Option<crate::media::player::PlayerHandle> {
        let player = crate::media::shell_player()?;
        self.play_with(
            id,
            player,
            playback_here(),
            |player, item| player.open(item, Vec::new()),
            || {},
        )
    }

    fn can_trash(&self, id: PhotoId) -> bool {
        self.file_of(id).is_none_or(|photo| photo.can_trash)
    }

    fn shared_itself(&self, id: PhotoId) -> bool {
        self.file_of(id).is_some_and(|photo| photo.shared_itself)
    }

    fn trash(&mut self, ids: &[PhotoId]) -> Result<(), Left> {
        let now = stamp(&self.engine);
        self.look(&now);
        let rows = self.rows(ids).ok_or(Left::Unavailable)?;
        // What the press names, as it is now: Undo is for exactly these, whatever a read in between lists.
        let before: Vec<(String, Option<LibraryPhoto>)> = ids
            .iter()
            .zip(&rows)
            .map(|(id, row)| (row.id.clone(), self.file_of(*id).cloned()))
            .collect();
        let asked = self.trash.trash(&rows).map_err(left_of);
        if asked.is_ok() {
            for (file_id, photo) in before {
                if let Some(photo) = photo {
                    self.offered.insert(file_id, photo);
                }
            }
        }
        asked
    }

    fn restore(&mut self, ids: &[PhotoId]) -> Result<(), Left> {
        let now = stamp(&self.engine);
        self.look(&now);
        let rows = self.rows(ids).ok_or(Left::Unavailable)?;
        self.trash.restore(&rows).map_err(left_of)
    }

    fn can_restore(&self, id: PhotoId) -> bool {
        self.rows(&[id]).is_some_and(|rows| rows.iter().all(|row| self.trash.can_restore(&row.id)))
    }
}
