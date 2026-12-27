//! Photos and thumbnails, for a host without a UI toolkit (the native Photos window and every grid of thumbnails):
//! the photos and videos of the signed-in account ([`Engine::photos_library`]), one thumbnail as pixels
//! ([`Engine::thumbnail_pixels_for`]), a video's length where a copy is on this PC ([`Engine::video_seconds_for`]) and
//! Keep on this PC for the session of a press ([`Engine::set_kept_for`]).
//!
//! Where it comes from: the library is read from the signed-in account's local state, through the account-bound
//! handle (task 2488): a state that is not the session's answers nothing. A thumbnail is the encrypted blob another
//! client stored with the file, fetched and decrypted IN MEMORY by the path every other thumbnail uses
//! (`EngineBridge::finder_thumbnail`: the same keys). No crypto of its own. While this PC is uploading a change
//! of the file, no picture is handed over (the stored one is the previous version's). Between that upload and the
//! upload of the new version's pictures the previous picture can still be fetched: the sync engine's own mark for
//! that moment is not visible from here, so a host must not hold a picture for ever (it asks again).
//!
//! Session rule: a thumbnail is asked FOR a session (the one the host read at its press or when the tile came into
//! view). The token and the vault key leave the session's lock only while that session is the one in memory, and the
//! pixels are handed over only while it still is ([`Engine::session_is_still`], asked with no session change half
//! done). Every answer carries that generation, for the host to compare.
//!
//! What is written: nothing by a thumbnail or the library (resolving the key of a file in a shared folder may record
//! that folder's custody, the engine's own ratchet, as every download of such a file does). The decrypted picture
//! and its pixels live in [`Zeroizing`] buffers, wiped when dropped; the picture decoder's own scratch memory is
//! freed, not overwritten. A picture is refused before it is decoded when it is larger than [`MAX_ENCODED`], and
//! while decoding when it is wider or higher than [`MAX_SIDE`]: a thumbnail in a shared folder is someone else's input.
//!
//! BLOCKS: every call here is a worker's (the state database, the network, a decode). Must not: log or return a
//! name, a path, a key or a pixel outside the answer types.

use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use zeroize::{Zeroize, Zeroizing};

use super::settings_api::{AccountCallError, kind_of};
use super::{CredentialStores, Engine, LocalStateRefused};
use crate::account::{AccountRuntime, SessionGeneration};
use crate::api_client::ApiClient;
use crate::drive_v2::model::{is_photo_or_video, leaf_name, mime_for_name, photo_date};
use crate::drive_v2::photo_meta::{self, PhotoMeta};
use crate::engine_bridge::{
    EngineBridge, ThumbnailNotYet, UnknownItem, error_http_status, local_file_path_under_sync_root,
};
use crate::preview_store::{PictureFormat, PictureSlot, StoredPicture};
use crate::state_db::{FileStatus, StateDb};

#[cfg(test)]
#[path = "photos_api_tests.rs"]
mod tests;

/// How often a thumbnail under way asks whether its session ended.
const ASK_EVERY: Duration = Duration::from_millis(50);

/// C2: what a "no medium thumbnail" is known at: the row's time, its version, and what its `has_thumbnail` said then.
/// A new version of the file, or a flag the sync wrote since (another device sent a thumbnail), is another fact.
type AbsentAt = (i64, i64, Option<bool>);

/// C2: the files whose medium thumbnail the server answered 404 for, in ONE session (0.9.0-mac.46 asked each again at
/// every look and every pass of the background fill: 55 % of its thumbnail requests). Memory only, ids only; a new
/// session starts empty. A file that gets a thumbnail is asked again because its row's flag or version changes.
#[derive(Default)]
pub(crate) struct NoThumbnailSeen(std::sync::Mutex<(Option<SessionGeneration>, HashMap<String, AbsentAt>)>);

impl NoThumbnailSeen {
    fn seen(&self, session: SessionGeneration, file_id: &str, at: AbsentAt) -> bool {
        let held = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        held.0 == Some(session) && held.1.get(file_id) == Some(&at)
    }

    fn note(&self, session: SessionGeneration, file_id: &str, at: AbsentAt) {
        let mut held = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if held.0 != Some(session) {
            *held = (Some(session), HashMap::new());
        }
        held.1.insert(file_id.to_string(), at);
    }
}

/// C2: where `file_id`'s row stands for [`AbsentAt`], and whether the server is known to hold no medium thumbnail of
/// it there: the row's `has_thumbnail` says none (dc-168), or it answered 404 this session and the row did not
/// change since. `None`: no such row. Reads only.
fn medium_absent(
    db: &StateDb,
    seen: &NoThumbnailSeen,
    session: SessionGeneration,
    file_id: &str,
) -> Option<(AbsentAt, bool)> {
    let row = db.get_file(file_id).ok().flatten()?;
    let version = db.get_file_contract_state(file_id).ok().flatten()?.current_version;
    let flag = db.server_has_thumbnail(file_id, version).ok().flatten();
    let at = (row.remote_updated_at, version, flag);
    Some((at, flag == Some(false) || seen.seen(session, file_id, at)))
}

/// dm-96 (RC19/20): ONE API client per session for the Photos grid's thumbnails and the viewer's opens, so a picture
/// does not pay a TLS handshake of its own, the direct-transfer discovery is asked once, and a 429 pauses every one
/// of these requests together (the pause lives in the client). Found by the account, the session's generation and
/// the API base. The process holds the client only weakly; the strong hold is a keeper task on the engine's runtime
/// that lets it go as soon as the session moves on (every sign-in, unlock, lock and sign-out moves it), the account
/// is gone or the runtime shuts down. So the token and the vault key inside it (wiped when it drops) do not outlive
/// the session by more than [`KEEPER_ASKS_EVERY`], plus a request still holding it.
struct SessionClient {
    acct: std::sync::Weak<AccountRuntime>,
    session: SessionGeneration,
    api_base: String,
    api: std::sync::Weak<ApiClient>,
}

static SESSION_CLIENTS: std::sync::Mutex<Vec<SessionClient>> = std::sync::Mutex::new(Vec::new());

/// How often the keeper of a session's client asks whether its session moved on.
const KEEPER_ASKS_EVERY: Duration = Duration::from_millis(100);

/// The client of `session` of `acct` against `api_base`: the one already held, or one `build` makes (then kept for
/// the session, see [`SessionClient`]). The caller asked `while_session_is` for `session` first, and asks again at its
/// hand-over, as without the cache: a client is never found for another session, as the generation is in the key.
pub(crate) fn session_client(
    acct: &Arc<AccountRuntime>,
    session: SessionGeneration,
    api_base: &str,
    runtime: &tokio::runtime::Handle,
    build: impl FnOnce() -> ApiClient,
) -> Arc<ApiClient> {
    let mut clients = SESSION_CLIENTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    clients.retain(|held| held.api.strong_count() > 0 && held.acct.strong_count() > 0);
    let found = clients
        .iter()
        .filter(|held| std::ptr::eq(held.acct.as_ptr(), Arc::as_ptr(acct)))
        .find(|held| held.session == session && held.api_base == api_base)
        .and_then(|held| held.api.upgrade());
    if let Some(api) = found {
        return api;
    }
    // Built under the lock: the six workers of a grid that opens at once share one, not build six.
    let api = Arc::new(build());
    clients.retain(|held| !std::ptr::eq(held.acct.as_ptr(), Arc::as_ptr(acct)));
    clients.push(SessionClient {
        acct: Arc::downgrade(acct),
        session,
        api_base: api_base.to_owned(),
        api: Arc::downgrade(&api),
    });
    drop(clients);
    let (kept, watched) = (Arc::clone(&api), Arc::downgrade(acct));
    runtime.spawn(async move {
        let _kept = kept;
        loop {
            tokio::time::sleep(KEEPER_ASKS_EVERY).await;
            if !watched.upgrade().is_some_and(|acct| acct.session_unchanged_since(session)) {
                break;
            }
        }
    });
    api
}

/// The largest encrypted-then-decrypted picture that is decoded at all.
pub const MAX_ENCODED: usize = 8 * 1024 * 1024;

/// The widest and highest stored picture that is decoded.
pub const MAX_SIDE: u32 = 4096;

/// One photo or video of the library. Holds a decrypted name and path: its `Debug` prints neither.
#[derive(Clone, PartialEq, Eq)]
pub struct LibraryPhoto {
    pub id: String,
    pub name: String,
    /// The folders above it, outermost first.
    pub folders: Vec<String>,
    pub bytes: u64,
    /// Modified, in Unix seconds: when the row last changed (a new version, a rename). The change moves it; it is not
    /// when the photo was taken.
    pub modified_at: i64,
    /// When the photo was taken, in Unix seconds (negative before 1970): the day in the file's encrypted record, else
    /// the server's creation time of it. `None`: neither is known yet; the photo is then dated by `modified_at`
    /// ([`LibraryPhoto::date`]). Both were stored when the row came in: nothing is opened to read the library.
    pub taken_at: Option<i64>,
    pub video: bool,
    /// Kept on this PC (Available offline), by its own pin or a folder's.
    pub kept: bool,
    /// A copy is on this PC now.
    pub on_this_pc: bool,
    /// Uploading from this PC now.
    pub uploading: bool,
    /// The device whose backup holds it: the device folder under the Backups root (LD-0113).
    pub device: Option<String>,
    /// The version number Beebeeb recorded (1: the only one).
    pub versions: i64,
    /// The account may delete it: not a photo somebody shared itself, nor one shared to be looked at only.
    pub can_trash: bool,
    /// Somebody shared the photo itself: only they can move or delete it.
    pub shared_itself: bool,
}

impl std::fmt::Debug for LibraryPhoto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibraryPhoto")
            .field("bytes", &self.bytes)
            .field("video", &self.video)
            .finish_non_exhaustive()
    }
}

impl LibraryPhoto {
    /// The date Photos groups, sorts and titles the photo by, in Unix seconds: when it was taken if Beebeeb knows, else
    /// its row's modified time. A thumbnail put, a rename or any other server operation moves neither.
    pub fn date(&self) -> i64 {
        photo_date(self.modified_at, self.taken_at)
    }

    /// Whether [`LibraryPhoto::date`] is a taken date (`true`) or the modified time standing in for one.
    pub fn date_is_taken(&self) -> bool {
        self.taken_at.is_some_and(|at| at != 0)
    }
}

/// The library, newest first, and the session it was read for.
#[derive(Clone, PartialEq, Eq)]
pub struct PhotosLibrary {
    pub session: SessionGeneration,
    pub photos: Vec<LibraryPhoto>,
}

impl std::fmt::Debug for PhotosLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhotosLibrary")
            .field("session", &self.session)
            .field("photos", &self.photos.len())
            .finish()
    }
}

/// Which stored picture is asked for, and how it is cut. The host never crops or scales a picture itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThumbCut {
    /// The middle of the picture as a square (the stored medium picture), at most `MAX_SQUARE` a side.
    Square,
    /// [`ThumbCut::Square`] for a tile of more than `MAX_SQUARE` screen pixels: the same middle, as large as the stored
    /// medium picture holds it (at most 576 a side for a photo of 4 by 3).
    SquareLarge,
    /// The middle of the picture as an upright strip of 36 by 52 (from the stored medium picture: the one every
    /// client stores; a small one is not always there).
    Strip,
    /// The whole stored large picture, at its own proportions, at most `MAX_WHOLE` a side.
    Whole,
    /// dm-172: the whole stored medium picture, at its own proportions (never cropped): what the viewer shows while
    /// the large one is out or refused.
    WholeMedium,
}

/// A square is handed over no larger than this a side.
pub const MAX_SQUARE: u32 = 320;

/// A whole picture is handed over no wider and no higher than this.
pub const MAX_WHOLE: u32 = 2048;

impl ThumbCut {
    /// The server's variant this cut is made from.
    pub fn variant(self) -> &'static str {
        match self {
            ThumbCut::Square => "medium",
            ThumbCut::SquareLarge => "medium",
            ThumbCut::Strip => "medium",
            ThumbCut::Whole => "large",
            ThumbCut::WholeMedium => "medium",
        }
    }
}

/// A thumbnail as pixels (RGBA, 8 bit, row by row), and the session it was decrypted for.
pub struct ThumbPixels {
    pub session: SessionGeneration,
    pub width: u32,
    pub height: u32,
    pub rgba: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for ThumbPixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThumbPixels")
            .field("session", &self.session)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// Why no thumbnail was handed over. Never the server's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbRefused {
    /// The server answered 429: ask again after `retry_after` (its Retry-After; a minute when it named none).
    RateLimited { retry_after: Duration },
    /// No session in memory, or not the one it was asked for.
    NotSignedIn,
    /// The server ended the session.
    SessionEnded,
    /// The local state is another account's.
    NotYours,
    Offline,
    /// The file has no stored picture of this size, is not this account's, or a new version's is still on its way.
    NoThumbnail,
    /// The stored picture is too large to decode, or does not decode.
    Unreadable,
    Failed,
}

impl ThumbRefused {
    /// A fixed word for a log line.
    pub fn kind(self) -> &'static str {
        match self {
            ThumbRefused::RateLimited { .. } => "rate limited",
            ThumbRefused::NotSignedIn => "not signed in",
            ThumbRefused::SessionEnded => "session ended",
            ThumbRefused::NotYours => "another account's state",
            ThumbRefused::Offline => "offline",
            ThumbRefused::NoThumbnail => "no thumbnail",
            ThumbRefused::Unreadable => "unreadable",
            ThumbRefused::Failed => "failed",
        }
    }
}

fn refused(refusal: LocalStateRefused) -> ThumbRefused {
    match refusal {
        LocalStateRefused::SessionEnded => ThumbRefused::SessionEnded,
        LocalStateRefused::NothingSynced => ThumbRefused::NoThumbnail,
        LocalStateRefused::Unreadable => ThumbRefused::Failed,
        refusal if refusal.not_this_accounts() => ThumbRefused::NotYours,
        _ => ThumbRefused::NotSignedIn,
    }
}

/// The kind of a failed fetch, read from the error's chain (never its text).
fn failure(error: anyhow::Error) -> ThumbRefused {
    // Not yet (a new version's picture is on its way), or an id the local state does not know.
    if error
        .chain()
        .any(|cause| cause.is::<ThumbnailNotYet>() || cause.is::<UnknownItem>())
    {
        return ThumbRefused::NoThumbnail;
    }
    if matches!(error_http_status(&error), Some(403 | 404)) {
        return ThumbRefused::NoThumbnail;
    }
    if let Some(retry_after) = rate_limit_of(&error) {
        return ThumbRefused::RateLimited { retry_after };
    }
    match kind_of(&error) {
        AccountCallError::SessionEnded => ThumbRefused::SessionEnded,
        AccountCallError::Offline => ThumbRefused::Offline,
        AccountCallError::NotSignedIn => ThumbRefused::NotSignedIn,
        AccountCallError::Unavailable | AccountCallError::ServerError | AccountCallError::Unreadable => {
            ThumbRefused::Failed
        }
    }
}

/// The wait a 429 asks for (its Retry-After seconds, a minute when it has none); `None` for any other error.
pub(super) fn rate_limit_of(error: &anyhow::Error) -> Option<Duration> {
    error.chain().find_map(|cause| {
        match cause.downcast_ref::<crate::api_client::DesktopApiError>() {
            Some(crate::api_client::DesktopApiError::HttpStatus {
                status,
                retry_after_secs,
                ..
            }) if status.as_u16() == 429 => Some(Duration::from_secs(retry_after_secs.unwrap_or(60))),
            _ => None,
        }
    })
}

#[cfg(test)]
mod rate_limit_tests {
    use super::*;
    use crate::api_client::DesktopApiError;

    fn status(code: u16, retry_after_secs: Option<u64>) -> anyhow::Error {
        anyhow::Error::from(DesktopApiError::HttpStatus {
            status: reqwest::StatusCode::from_u16(code).unwrap(),
            snippet: String::new(),
            retry_after_secs,
        })
    }

    #[test]
    fn a_429_with_retry_after_5_is_rate_limited_for_5_seconds() {
        assert_eq!(
            failure(status(429, Some(5))),
            ThumbRefused::RateLimited {
                retry_after: Duration::from_secs(5)
            }
        );
    }

    #[test]
    fn a_429_without_retry_after_waits_a_minute() {
        assert_eq!(
            failure(status(429, None)),
            ThumbRefused::RateLimited {
                retry_after: Duration::from_secs(60)
            }
        );
    }

    /// The real `download_thumbnail` against a local mock: the header reaches the fill (seconds and HTTP date).
    #[tokio::test]
    async fn a_downloaded_thumbnail_429_reaches_the_fill_with_its_retry_after() {
        use std::io::{Read, Write};
        async fn refused_with(header: String) -> ThumbRefused {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut request = [0u8; 4096];
                    let _ = stream.read(&mut request);
                    let reply = format!(
                        "HTTP/1.1 429 Too Many Requests\r\n{header}content-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(reply.as_bytes());
                }
            });
            let client = crate::api_client::ApiClient::new(base, "tok".into(), [0u8; 32]);
            failure(client.download_thumbnail("f", "small").await.unwrap_err())
        }
        assert_eq!(
            refused_with("Retry-After: 7\r\n".into()).await,
            ThumbRefused::RateLimited {
                retry_after: Duration::from_secs(7)
            }
        );
        let date = (chrono::Utc::now() + chrono::Duration::seconds(40)).format("%a, %d %b %Y %H:%M:%S GMT");
        let ThumbRefused::RateLimited { retry_after } = refused_with(format!("Retry-After: {date}\r\n")).await else {
            panic!("not rate limited")
        };
        assert!((38..=40).contains(&retry_after.as_secs()), "{retry_after:?}");
    }

    #[test]
    fn a_500_is_failed_not_rate_limited() {
        assert_eq!(failure(status(500, Some(5))), ThumbRefused::Failed);
    }
}

/// The decrypted picture as pixels, cut as asked. `None`: too large, or it does not decode.
/// How the encoded picture the server sent is stored: by its own signature. Anything else is not kept.
fn picture_format_of(encoded: &[u8]) -> Option<PictureFormat> {
    match image::guess_format(encoded).ok()? {
        image::ImageFormat::WebP => Some(PictureFormat::Webp),
        image::ImageFormat::Jpeg => Some(PictureFormat::Jpeg),
        image::ImageFormat::Png => Some(PictureFormat::Png),
        _ => None,
    }
}

fn cut_pixels(encoded: &[u8], cut: ThumbCut) -> Option<(u32, u32, Zeroizing<Vec<u8>>)> {
    if encoded.len() > MAX_ENCODED {
        return None;
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(encoded))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(u64::from(MAX_SIDE) * u64::from(MAX_SIDE) * 4);
    reader.limits(limits);
    let mut whole = reader.decode().ok()?.into_rgba8();
    let (w, h) = whole.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    // The part that is kept: the middle, at the proportions of the cut.
    let (keep_w, keep_h) = match cut {
        ThumbCut::Whole | ThumbCut::WholeMedium => (w, h),
        ThumbCut::Square | ThumbCut::SquareLarge => (w.min(h), w.min(h)),
        // 36 by 52: as high as the picture where it is wide enough, else as wide as it is.
        ThumbCut::Strip => {
            let wide = (u64::from(h) * 36 / 52).max(1) as u32;
            if wide <= w {
                (wide, h)
            } else {
                (w, ((u64::from(w) * 52 / 36).max(1) as u32).min(h))
            }
        }
    };
    let part = image::imageops::crop(&mut whole, (w - keep_w) / 2, (h - keep_h) / 2, keep_w, keep_h).to_image();
    // Scaled down to the cut's cap, keeping its proportions.
    let cap = match cut {
        ThumbCut::Square => MAX_SQUARE,
        ThumbCut::Strip | ThumbCut::SquareLarge | ThumbCut::Whole | ThumbCut::WholeMedium => MAX_WHOLE,
    };
    let out = if keep_w > cap || keep_h > cap {
        let small = image::imageops::thumbnail(
            &part,
            (u64::from(keep_w) * u64::from(cap) / u64::from(keep_w.max(keep_h))).max(1) as u32,
            (u64::from(keep_h) * u64::from(cap) / u64::from(keep_w.max(keep_h))).max(1) as u32,
        );
        let mut part = part.into_raw();
        part.zeroize();
        small
    } else {
        part
    };
    let mut whole = whole.into_raw();
    whole.zeroize();
    let (out_w, out_h) = out.dimensions();
    Some((out_w, out_h, Zeroizing::new(out.into_raw())))
}

impl<C: CredentialStores> Engine<C> {
    /// The one client of `session` ([`session_client`]), for a thumbnail or a viewer's open. `token` and `key` are
    /// the copies the caller took from that session; the token moves into a client that is built, else it is wiped.
    pub(crate) fn session_api(
        &self,
        session: SessionGeneration,
        mut token: Zeroizing<String>,
        key: &[u8; 32],
    ) -> Arc<ApiClient> {
        session_client(&self.acct, session, &self.config.api_base, self.runtime.handle(), || {
            ApiClient::new(self.config.api_base.clone(), std::mem::take(&mut *token), *key)
        })
    }

    /// Every photo and video of the signed-in account's local state, newest first (then by path), in one pass.
    /// Read through the account-bound handle: a state that is not the session's answers nothing. No network.
    ///
    /// Photo sources (DW-0604): a photo at or under a folder the session's account added and switched off is left
    /// out. The account's folders are read once per call, for the session's own user id; with no user id known,
    /// none is hidden (the library as it is with no folder added).
    pub fn photos_library(&self) -> Result<PhotosLibrary, LocalStateRefused> {
        // First: a session change during the read makes the library older than the session, never newer.
        let session = self.acct.session_generation();
        let user_id = self.session_identity().ok().and_then(|identity| identity.user_id);
        let photos = self
            .local_state()?
            .with(|db| {
                let hidden = match user_id.as_deref() {
                    Some(user_id) => hidden_folders(db, user_id)?,
                    None => Vec::new(),
                };
                library(db, &hidden)
            })?
            .ok_or(LocalStateRefused::Unreadable)?;
        Ok(PhotosLibrary { session, photos })
    }

    /// The thumbnail of the file `file_id`, decrypted in memory FOR `session` and cut as `cut` says. See the
    /// module's doc for the session rule and for what is refused before and while decoding.
    pub fn thumbnail_pixels_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        cut: ThumbCut,
    ) -> Result<ThumbPixels, ThumbRefused> {
        // The account-bound handle first (it answers nothing for a session the server ended), then the token and
        // the key of the session asked for: copied under the session's lock, and only while it is that session.
        // The read handle (fix-all C1): nothing here writes the local state, and a handle for changes is a fresh
        // read-write open per tile (journal mode, write lock, schema migration) behind the sync engine's writes.
        let state = self.local_state().map_err(refused)?;
        if self.acct.session.is_poisoned() {
            return Err(ThumbRefused::NotSignedIn);
        }
        let (token, key) = self
            .acct
            .while_session_is(&self.writes, session, |current| {
                (Zeroizing::new(current.token.clone()), Zeroizing::new(current.master_key))
            })
            .ok_or(ThumbRefused::NotSignedIn)?;
        // The file's version, the number of its content and whether this PC is uploading a change of it, read once
        // (dm-156): a picture kept for this version or this content is the picture, whatever the network does. The
        // number is read before the row: a change that lands between the two reads never gives its number to a
        // picture found by the time before it.
        let (version, content, uploading) = state
            .with_shared(|db| {
                let content = db
                    .get_file_contract_state(file_id)
                    .ok()
                    .flatten()
                    .map_or(0, |row| row.current_version.max(0));
                match db.get_file(file_id) {
                    Ok(Some(row)) => (
                        Some(row.remote_updated_at.max(0)),
                        content,
                        row.status == FileStatus::Uploading,
                    ),
                    _ => (None, 0, false),
                }
            })
            .map_err(refused)?;
        let slot = if cut == ThumbCut::Whole {
            PictureSlot::Large
        } else {
            PictureSlot::Medium
        };
        // Kept bytes that do not decode are not trusted: fetched again below, and replaced.
        if let (Some(version), false) = (version, uploading)
            && let Some(kept) = self.stored_picture_at_for(session, file_id, slot, version, content)
            && let Some((width, height, rgba)) = cut_pixels(&kept.bytes, cut)
        {
            if !self.session_is_still(session, &key) {
                return Err(ThumbRefused::NotSignedIn);
            }
            // Kept without the number of its content: it is this content's (found by the row's time), so it gets the
            // number now.
            if kept.content_version == 0 && content > 0 {
                let _ = self.keep_picture_for(
                    session,
                    file_id,
                    StoredPicture {
                        content_version: content,
                        ..kept
                    },
                );
            }
            return Ok(ThumbPixels {
                session,
                width,
                height,
                rgba,
            });
        }
        let mut asked_at: Option<AbsentAt> = None;
        // A file in a shared-with-me folder whose custody this PC has not remembered yet (or whose deferred index
        // waits for it): the key path writes that once, so this one fetch goes through a handle for changes. Every
        // later tile of the folder finds the custody row and reads only.
        let writes_custody = state.with(|db| custody_write_due(db, file_id)).map_err(refused)?;
        let change_state = if writes_custody {
            Some(self.local_state_for_changes().map_err(refused)?)
        } else {
            None
        };
        let fetched = change_state
            .as_ref()
            .unwrap_or(&state)
            .with_shared(|db| {
                // A file this PC is uploading a change of: the stored picture is the previous version's. Not yet.
                if matches!(db.get_file(file_id), Ok(Some(row)) if row.status == FileStatus::Uploading) {
                    return Ok(Err(anyhow::Error::new(ThumbnailNotYet)));
                }
                // C2: the server is known to have none (the row's flag, or its 404 earlier this session): not asked.
                // The flag is the medium picture's, so the large one is asked as before.
                if cut != ThumbCut::Whole
                    && let Some((at, absent)) = medium_absent(&db, &self.no_thumbnail, session, file_id)
                {
                    if absent {
                        return Err(ThumbRefused::NoThumbnail);
                    }
                    asked_at = Some(at);
                }
                let api = self.session_api(session, token, &key);
                let bridge = EngineBridge::new(self.identity, db, api);
                self.runtime.block_on(async {
                    let mut fetch = std::pin::pin!(bridge.finder_thumbnail(file_id, cut.variant()));
                    loop {
                        match tokio::time::timeout(ASK_EVERY, fetch.as_mut()).await {
                            Ok(done) => break Ok(done),
                            Err(_) if !self.acct.session_unchanged_since(session) => {
                                break Err(ThumbRefused::NotSignedIn);
                            }
                            Err(_) => {}
                        }
                    }
                })
            })
            .map_err(refused)??;
        let encoded = fetched.map_err(|error| {
            // C2: a 404 (never a 403, a 429 or a failure) is remembered for this session, at the row as it was asked.
            if let (Some(at), Some(404)) = (asked_at, error_http_status(&error)) {
                self.no_thumbnail.note(session, file_id, at);
            }
            failure(error)
        })?;
        let (width, height, rgba) = cut_pixels(&encoded, cut).ok_or(ThumbRefused::Unreadable)?;
        // What the server sent is kept, sealed, for the next look (dm-156). Only a picture that decoded; a refusal
        // of the store loses nothing here.
        if let (Some(version), false) = (version, uploading)
            && let Some(format) = picture_format_of(&encoded)
        {
            let _ = self.keep_picture_for(
                session,
                file_id,
                StoredPicture {
                    version,
                    content_version: content,
                    slot,
                    format,
                    px: width.max(height),
                    server_bytes: None,
                    bytes: Zeroizing::new(encoded.to_vec()),
                },
            );
        }
        // The hand-over: only while the session in memory is the one the token and the key were copied from.
        if !self.session_is_still(session, &key) {
            return Err(ThumbRefused::NotSignedIn);
        }
        Ok(ThumbPixels {
            session,
            width,
            height,
            rgba,
        })
    }

    /// C2: the server is known to hold no medium thumbnail of `file_id` at its version now, FOR `session`: asking
    /// [`Engine::thumbnail_pixels_for`] for it makes no request. A read of the state database only; never the network.
    pub fn medium_thumbnail_known_absent_for(&self, session: SessionGeneration, file_id: &str) -> bool {
        match self.local_state() {
            Ok(state) if state.session() == session => state
                .with(|db| medium_absent(db, &self.no_thumbnail, session, file_id).is_some_and(|(_, absent)| absent))
                .unwrap_or(false),
            _ => false,
        }
    }

    /// The length in whole seconds of the video `file_id`, read from the head of the copy ON THIS PC, for `session`.
    /// `None`: it is no video, it is online only (it is never downloaded for this), or its head does not say.
    /// Reads at most [`photo_meta::HEAD_BYTES`] of the file. No network.
    pub fn video_seconds_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
    ) -> Result<Option<u64>, LocalStateRefused> {
        let state = self.local_state()?;
        if state.session() != session {
            return Err(LocalStateRefused::SessionChanged);
        }
        let entry = state
            .with(|db| db.get_file(file_id))?
            .map_err(|_| LocalStateRefused::Unreadable)?;
        let Some(entry) = entry.filter(|entry| !entry.is_dir() && entry.status == FileStatus::Local) else {
            return Ok(None);
        };
        if !mime_for_name(&leaf_name(&entry)).is_some_and(|mime| mime.starts_with("video/")) {
            return Ok(None);
        }
        let Some(sync_root) = crate::config::DesktopConfig::load_for(self.identity)
            .ok()
            .and_then(|config| config.sync_root)
        else {
            return Ok(None);
        };
        // Dm-72: on a Mac the copy is Finder's; one in the engine's own folder (kept before dm-71) is read as before.
        let mut facts = None;
        if crate::file_provider_port::local_copies_are_finders() {
            crate::file_provider_port::with_finder_copy(file_id, &mut |path| facts = Some(facts_of_path(path, true)));
        }
        let facts = facts
            .filter(|facts| facts.duration_seconds.is_some())
            .unwrap_or_else(|| {
                let Some(rel) = self.rel_on_disk(&entry).filter(|_| self.place_is_this_rows(&sync_root, &entry)) else {
                    return PhotoMeta::default();
                };
                facts_of_copy(&sync_root, &rel, true)
            });
        // Handed over only for the session it was read for.
        state.still_this_session()?;
        Ok(facts.duration_seconds)
    }

    /// The copy ON THIS PC of the picture `file_id`, for `session`: its version, and a way to read its bytes.
    /// `None`: it is no picture, it is online only or not wholly here (it is never downloaded for this), it is
    /// being changed, or it is larger than `max_bytes`. Reads nothing of the file itself. No network.
    pub fn local_picture_copy_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        max_bytes: u64,
    ) -> Result<Option<LocalPicture>, LocalStateRefused> {
        let state = self.local_state()?;
        if state.session() != session {
            return Err(LocalStateRefused::SessionChanged);
        }
        let entry = state
            .with(|db| db.get_file(file_id))?
            .map_err(|_| LocalStateRefused::Unreadable)?;
        let Some(entry) = entry.filter(|entry| !entry.is_dir() && entry.status == FileStatus::Local) else {
            return Ok(None);
        };
        if !mime_for_name(&leaf_name(&entry)).is_some_and(|mime| mime.starts_with("image/")) {
            return Ok(None);
        }
        // Dm-72: on a Mac the copy of a file kept there is Finder's (the File Provider's materialised item); the
        // engine's own folder holds none since dm-71. It is the picture's copy while its every byte is on disk (an
        // online-only item is a file without them: asked from its attributes, never opened) and it is the version the
        // local state holds (after a newer version came in, Finder's copy is the older one until the system has
        // fetched it again). Otherwise the engine's own folder is asked, as everywhere (a file kept before dm-71).
        if crate::file_provider_port::local_copies_are_finders() {
            let behind = state
                .with(|db| super::viewer_api::copy_is_behind(db, file_id))?
                .unwrap_or(true);
            let mut fits = false;
            if !behind {
                crate::file_provider_port::with_finder_copy(file_id, &mut |path| fits = copy_fits(path, max_bytes));
            }
            if fits {
                state.still_this_session()?;
                return Ok(Some(LocalPicture {
                    version: entry.remote_updated_at.max(0),
                    at: CopyAt::Finder(file_id.to_string()),
                    max_bytes,
                }));
            }
        }
        let Some(sync_root) = crate::config::DesktopConfig::load_for(self.identity)
            .ok()
            .and_then(|config| config.sync_root)
        else {
            return Ok(None);
        };
        let place = self.rel_on_disk(&entry).filter(|_| self.place_is_this_rows(&sync_root, &entry));
        let Some(Ok(path)) = place.map(|rel| local_file_path_under_sync_root(&sync_root, &rel)) else {
            return Ok(None);
        };
        if !copy_fits(&path, max_bytes) {
            return Ok(None);
        }
        state.still_this_session()?;
        Ok(Some(LocalPicture {
            version: entry.remote_updated_at.max(0),
            at: CopyAt::Path(path),
            max_bytes,
        }))
    }

    /// [`Engine::set_kept`] for the session of a press: nothing is changed unless the session in memory is still
    /// `session`. `Err` in the same fixed words.
    pub fn set_kept_for(&self, session: SessionGeneration, file_id: &str, kept: bool) -> Result<(), String> {
        if !self.acct.session_unchanged_since(session) {
            return Err(super::kept_api::NOT_SIGNED_IN.to_string());
        }
        self.set_kept_in(Some(session), file_id, kept)
    }
}

/// A picture's copy on this PC, found by [`Engine::local_picture_copy_for`]. Holds the path; says only the version.
pub struct LocalPicture {
    /// The version the copy was last in step with the account at (a thumbnail made of it is kept under this).
    pub version: i64,
    at: CopyAt,
    max_bytes: u64,
}

/// Where a picture's copy is: a file in the engine's own folder, or (a Mac, dm-72) Finder's copy of the item, whose
/// place is asked of the system again at every read.
enum CopyAt {
    Path(std::path::PathBuf),
    Finder(String),
}

impl LocalPicture {
    /// BLOCKS (the disk): the copy's bytes. `None`: it went away, was freed meanwhile, grew past the limit or
    /// cannot be read. Never downloads.
    pub fn read(&self) -> Option<Zeroizing<Vec<u8>>> {
        match &self.at {
            CopyAt::Path(path) => read_copy(path, self.max_bytes),
            CopyAt::Finder(file_id) => {
                let mut bytes = None;
                crate::file_provider_port::with_finder_copy(file_id, &mut |path| {
                    bytes = read_copy(path, self.max_bytes)
                });
                bytes
            }
        }
    }
}

/// Whether the copy at `path` is wholly here (opening a placeholder on Windows, or an online-only item on a Mac,
/// would start a download) and holds between one byte and `max_bytes`. Asked from its attributes alone.
fn copy_fits(path: &std::path::Path, max_bytes: u64) -> bool {
    copy_is_wholly_here(path)
        && std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > 0 && metadata.len() <= max_bytes)
}

/// BLOCKS (the disk): the bytes of the copy at `path`, at most `max_bytes`. `None`: not wholly here, gone, grown
/// past the limit, empty or unreadable.
fn read_copy(path: &std::path::Path, max_bytes: u64) -> Option<Zeroizing<Vec<u8>>> {
    if !copy_is_wholly_here(path) {
        return None;
    }
    let mut bytes = Zeroizing::new(Vec::new());
    std::fs::File::open(path)
        .and_then(|file| file.take(max_bytes + 1).read_to_end(&mut bytes))
        .ok()?;
    (!bytes.is_empty() && bytes.len() as u64 <= max_bytes).then_some(bytes)
}

/// What the head of the copy at `rel_path` under `sync_root` says. Nothing for a path that leaves the folder or a
/// file that cannot be read.
fn facts_of_copy(sync_root: &std::path::Path, rel_path: &str, video: bool) -> PhotoMeta {
    let Ok(path) = local_file_path_under_sync_root(sync_root, rel_path) else {
        return PhotoMeta::default();
    };
    facts_of_path(&path, video)
}

/// What the head of the copy at `path` says. Nothing for a file that cannot be read.
fn facts_of_path(path: &std::path::Path, video: bool) -> PhotoMeta {
    // A video's length is read only from a copy that is wholly on this PC (the rule of the viewer's read): a freed
    // copy stays "Local" in the state for a while, and opening a placeholder on Windows starts a download.
    if video && !copy_is_wholly_here(path) {
        return PhotoMeta::default();
    }
    let mut head = Zeroizing::new(Vec::new());
    let read =
        std::fs::File::open(path).and_then(|file| file.take(photo_meta::HEAD_BYTES as u64).read_to_end(&mut head));
    if read.is_err() {
        return PhotoMeta::default();
    }
    photo_meta::from_head(&head, video)
}

/// Whether `path` is a plain file with every byte on this computer, asked from its attributes alone (nothing is
/// opened for data): not a folder, not a link, not offline or recalled on open (Windows) or dataless (macOS).
fn copy_is_wholly_here(path: &std::path::Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let attrs = beebeeb_backup::attrs_of(&metadata);
    !(attrs.is_dir || attrs.is_link || attrs.not_local)
}

/// The folders the account `user_id` added to Photo sources and switched off, by file id. `None`: they could not
/// be read (the library is not read either: a hidden folder's photos are never shown for a failed read).
fn hidden_folders(db: &StateDb, user_id: &str) -> Option<Vec<String>> {
    let folders = db.photo_folders(user_id).ok()?;
    Some(
        folders
            .into_iter()
            .filter(|(_, shown)| !shown)
            .map(|(id, _)| id)
            .collect(),
    )
}

/// Whether the state DB `path` is the folder `folder` or inside it (a subfolder's item too). Both may be stored
/// with a leading or trailing `/`; names compare exactly, as the state DB stores them. An empty `folder` holds
/// nothing.
pub(crate) fn at_or_under(path: &str, folder: &str) -> bool {
    let path = path.trim_matches('/');
    let folder = folder.trim_matches('/');
    !folder.is_empty() && (path == folder || path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/')))
}

/// The library of a state database, without what is at or under the folders `hidden` (file ids; a folder that no
/// longer exists is ignored). `None`: it could not be read.
fn library(db: &StateDb, hidden: &[String]) -> Option<Vec<LibraryPhoto>> {
    let roots: Vec<String> = db.backups_roots().ok()?.into_iter().map(|(_, path)| path).collect();
    // Each hidden folder's path, from its own row. One that cannot be read: no library, as its photos would show.
    let mut hidden_paths: Vec<String> = Vec::new();
    for id in hidden {
        if let Some(row) = db.get_file(id).ok()?
            && row.is_dir()
            && row.status != FileStatus::Trashing
        {
            let path = row.path.trim_matches('/');
            if !path.is_empty() {
                hidden_paths.push(path.to_string());
            }
        }
    }
    // The rows of the photos alone, each with whether it is pinned, its version and its stored date (the day in its
    // record, else the server's creation time): no file is opened and nothing decrypted for it.
    let mut rows: Vec<_> = db
        .photo_rows(is_photo_or_video)
        .ok()?
        .into_iter()
        .filter(|row| !hidden_paths.iter().any(|folder| at_or_under(&row.entry.path, folder)))
        .filter_map(|mut row| {
            let name = leaf_name(&row.entry);
            row.dated = row.dated.filter(|at| *at != 0);
            is_photo_or_video(&name).then_some((row, name))
        })
        .collect();
    // Newest first by the date Photos dates a photo by (taken, else modified), ties by path.
    rows.sort_by(|(a, _), (b, _)| {
        photo_date(b.entry.modified_at, b.dated)
            .cmp(&photo_date(a.entry.modified_at, a.dated))
            .then_with(|| a.entry.path.cmp(&b.entry.path))
    });
    let not_ours = db.not_ours_to_trash().ok()?;
    let mut photos = Vec::with_capacity(rows.len());
    for (photo, name) in rows {
        let row = photo.entry;
        let mut folders: Vec<String> = row
            .path
            .split('/')
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect();
        folders.pop();
        photos.push(LibraryPhoto {
            video: mime_for_name(&name).is_some_and(|mime| mime.starts_with("video/")),
            name,
            folders,
            bytes: u64::try_from(row.size_bytes).unwrap_or(0),
            modified_at: row.modified_at,
            taken_at: photo.dated,
            kept: photo.pinned,
            on_this_pc: row.status == FileStatus::Local,
            uploading: row.status == FileStatus::Uploading,
            device: photo_meta::backup_device(&roots, &row.path),
            versions: photo.version.max(1),
            can_trash: !not_ours.contains_key(&row.file_id),
            shared_itself: not_ours.get(&row.file_id).copied().unwrap_or(false),
            id: row.file_id,
        });
    }
    Some(photos)
}

/// dm-96: the Photos grid and the viewer share one client per session (its TLS link, its discovery and its 429 pause,
/// which lives in the client), and nothing of it outlives the session.
#[cfg(test)]
mod session_client_tests {
    use super::*;
    use crate::account::{AccountId, SessionTransition};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const BASE: &str = "https://api.beebeeb.io";

    fn client_of(
        acct: &Arc<AccountRuntime>,
        runtime: &tokio::runtime::Runtime,
        builds: &AtomicUsize,
    ) -> Arc<ApiClient> {
        let session = acct.session_generation();
        session_client(acct, session, BASE, runtime.handle(), || {
            builds.fetch_add(1, Ordering::SeqCst);
            ApiClient::new(BASE.into(), "tok".into(), [7; 32])
        })
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_time()
            .build()
            .expect("runtime")
    }

    #[test]
    fn two_thumbnail_fetches_of_one_session_share_one_client_and_its_429_pause() {
        let runtime = runtime();
        let acct = Arc::new(AccountRuntime::new(AccountId::new_v4()));
        let builds = AtomicUsize::new(0);
        let first = client_of(&acct, &runtime, &builds);
        drop(first.clone());
        let second = client_of(&acct, &runtime, &builds);
        // The same client, so the same `rate_pause`: a 429 one fetch meets pauses the other.
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(builds.load(Ordering::SeqCst), 1);
        // Still the one after every caller let go: the session keeps it.
        drop((first, second));
        let third = client_of(&acct, &runtime, &builds);
        assert_eq!(builds.load(Ordering::SeqCst), 1);
        drop(third);
    }

    #[test]
    fn a_session_that_moves_on_drops_its_client_and_the_next_gets_a_new_one() {
        let runtime = runtime();
        let acct = Arc::new(AccountRuntime::new(AccountId::new_v4()));
        let builds = AtomicUsize::new(0);
        let old = Arc::downgrade(&client_of(&acct, &runtime, &builds));
        acct.advance_session_generation_holding_session_write_lock(SessionTransition::SignOut);
        // The keeper lets the signed-out session's client (its token and key) go.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while old.strong_count() > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(old.strong_count(), 0, "the old session's client outlived it");
        let new = client_of(&acct, &runtime, &builds);
        assert_eq!(builds.load(Ordering::SeqCst), 2);
        drop(new);
    }

    #[test]
    fn another_account_never_gets_the_client() {
        let runtime = runtime();
        let (one, other) = (
            Arc::new(AccountRuntime::new(AccountId::new_v4())),
            Arc::new(AccountRuntime::new(AccountId::new_v4())),
        );
        let builds = AtomicUsize::new(0);
        let a = client_of(&one, &runtime, &builds);
        let b = client_of(&other, &runtime, &builds);
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(builds.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_client_goes_with_the_engine_runtime() {
        let runtime = runtime();
        let acct = Arc::new(AccountRuntime::new(AccountId::new_v4()));
        let builds = AtomicUsize::new(0);
        let held = Arc::downgrade(&client_of(&acct, &runtime, &builds));
        drop(runtime);
        assert_eq!(held.strong_count(), 0);
    }
}

/// Whether fetching a thumbnail of `file_id` will have to remember the custody of its shared folder: the file is in
/// a shared-with-me folder and that folder's custody row is missing, or its index repair still waits for it.
pub(crate) fn custody_write_due(db: &StateDb, file_id: &str) -> bool {
    let Ok(Some(contract)) = db.get_file_contract_state(file_id) else {
        return false;
    };
    if contract.namespace != crate::state_db::Namespace::SharedWithMe {
        return false;
    }
    let Some(root) = contract.shared_root_id.as_deref() else {
        return false;
    };
    !db.has_seen_folder_custody(root).unwrap_or(true) || db.shared_index_deferred(root).unwrap_or(false)
}
