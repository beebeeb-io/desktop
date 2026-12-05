//! The background fill of the preview store (dm-156): started when the Photos library is read, it keeps in the
//! store the medium thumbnails of the whole library, newest first, then the stored previews (the Preview slot) of the
//! newest [`PREVIEW_PHOTOS`] photos, so the Photos view draws from disk and does not fetch each time.
//!
//! - One worker at a time, on its own thread. It works for ONE session: when the session moves on (a lock, a
//!   sign-out, another sign-in) it stops at the next picture.
//! - It waits while sync is paused or the connection is metered (the engine's own hold), and goes on after.
//! - It stops for good at the store's cap: it never evicts a picture to make room for another.
//! - It reads the store first: a picture kept for the version in hand is not fetched again.
//!
//! Included from `thumbs.rs` (`#[path]`, as `thumbs_mac.rs` is). Must not: log an id, a name or a byte (counts only).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::photo_previews_api::PreviewsRefused;
use beebeeb_engine::app::photos_api::{ThumbCut, ThumbRefused};
use beebeeb_engine::app::{CredentialStores, Engine};
use beebeeb_engine::photo_previews::PreviewState;

use super::super::log;

/// How many of the newest photos get a stored preview.
pub const PREVIEW_PHOTOS: usize = 500;
/// How long the worker waits before it looks again while it is held (paused, metered).
const HELD_POLL: Duration = Duration::from_secs(5);
/// How often the store's size is read in the medium phase.
const USAGE_EVERY: usize = 16;

/// What the fill needs of the engine: a seam so the stop conditions can be tested with no network.
pub trait FillSource: Send + Sync + 'static {
    /// `session` is still the session in memory.
    fn session_is(&self, session: SessionGeneration) -> bool;
    /// Sync is paused, or the connection is metered.
    fn held(&self) -> bool;
    /// Make sure the medium thumbnail of `id` is in the store (fetched and kept if it is not).
    fn medium(&self, session: SessionGeneration, id: &str) -> Result<(), ThumbRefused>;
    /// The server's preview facts of the account's media, by id.
    fn preview_states(&self, session: SessionGeneration) -> Result<HashMap<String, PreviewState>, PreviewsRefused>;
    /// Make sure the stored preview of `id` is in the store.
    fn preview(&self, session: SessionGeneration, id: &str, expected: &PreviewState) -> Result<(), ThumbRefused>;
    /// The store's size and cap now.
    fn usage(&self, session: SessionGeneration) -> Option<(u64, u64)>;
}

impl<C: CredentialStores + 'static> FillSource for Engine<C> {
    fn session_is(&self, session: SessionGeneration) -> bool {
        self.session_turn() == session && self.has_session()
    }
    fn held(&self) -> bool {
        let metered = beebeeb_engine::config::DesktopConfig::load_for(crate::shell::identity::engine_identity())
            .ok()
            .and_then(|config| config.metered);
        self.is_paused() || beebeeb_engine::power::hold_now(metered, &beebeeb_engine::power::SystemPower).is_some()
    }
    fn medium(&self, session: SessionGeneration, id: &str) -> Result<(), ThumbRefused> {
        self.thumbnail_pixels_for(session, id, ThumbCut::Square).map(|_| ())
    }
    fn preview_states(&self, session: SessionGeneration) -> Result<HashMap<String, PreviewState>, PreviewsRefused> {
        Engine::preview_states_for(self, session)
    }
    fn preview(&self, session: SessionGeneration, id: &str, expected: &PreviewState) -> Result<(), ThumbRefused> {
        self.stored_preview_for(session, id, expected).map(|_| ())
    }
    fn usage(&self, session: SessionGeneration) -> Option<(u64, u64)> {
        self.preview_store_usage_for(session).map(|usage| (usage.bytes, usage.cap_bytes))
    }
}

/// The session a worker runs for, if one runs: one worker, whatever the number of library reads.
static RUNNING: Mutex<Option<SessionGeneration>> = Mutex::new(None);

/// A photo of the library as the fill needs it.
#[derive(Clone, Debug)]
pub struct FillPhoto {
    pub id: String,
    pub video: bool,
}

/// Starts the fill over `photos` (newest first) for `session`, unless one already runs for that session. Never
/// waits.
pub fn start<S: FillSource>(source: std::sync::Arc<S>, session: SessionGeneration, photos: Vec<FillPhoto>) {
    // The Photos source's own tests count the requests of a look: the fill is not started under test.
    if cfg!(test) {
        return;
    }
    {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        if *running == Some(session) || photos.is_empty() {
            return;
        }
        *running = Some(session);
    }
    let started = std::thread::Builder::new().name("preview-fill".into()).spawn(move || {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fill(&*source, session, &photos, HELD_POLL)
        }));
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        if *running == Some(session) {
            *running = None;
        }
        if let Ok(done) = done {
            log(&format!(
                "preview fill: {} thumbnails, {} previews, {:?}",
                done.thumbnails, done.previews, done.end
            ));
        }
    });
    if started.is_err() {
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = None;
        log("preview fill: could not start the worker");
    }
}

/// Why the fill ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Everything it was to do is done.
    Done,
    /// The store is at its cap.
    Cap,
    /// The session moved on (lock, sign-out, another sign-in).
    SessionEnded,
    /// The connection or the account refused in a way that will not change by asking again.
    Gave,
}

/// What a fill did.
#[derive(Debug)]
pub struct Filled {
    pub thumbnails: usize,
    pub previews: usize,
    pub end: End,
}

/// Waits while held. `false`: the session ended meanwhile.
fn wait_while_held<S: FillSource>(source: &S, session: SessionGeneration, poll: Duration) -> bool {
    loop {
        if !source.session_is(session) {
            return false;
        }
        if !source.held() {
            return true;
        }
        std::thread::sleep(poll);
    }
}

/// The fill itself, on the calling thread. `photos` newest first.
pub fn fill<S: FillSource>(source: &S, session: SessionGeneration, photos: &[FillPhoto], poll: Duration) -> Filled {
    let mut out = Filled {
        thumbnails: 0,
        previews: 0,
        end: End::Done,
    };
    let at_cap = |source: &S| source.usage(session).is_some_and(|(bytes, cap)| bytes >= cap);
    // Phase 1: the medium thumbnail of every photo and video.
    for (n, photo) in photos.iter().enumerate() {
        if !wait_while_held(source, session, poll) {
            out.end = End::SessionEnded;
            return out;
        }
        if n % USAGE_EVERY == 0 && at_cap(source) {
            out.end = End::Cap;
            return out;
        }
        match source.medium(session, &photo.id) {
            Ok(()) => out.thumbnails += 1,
            Err(ThumbRefused::NotSignedIn | ThumbRefused::SessionEnded | ThumbRefused::NotYours) => {
                out.end = End::SessionEnded;
                return out;
            }
            // Offline: nothing more to fetch now; a later library read starts it again.
            Err(ThumbRefused::Offline) => {
                out.end = End::Gave;
                return out;
            }
            // One picture that is not there or not readable does not stop the rest.
            Err(_) => {}
        }
    }
    // Phase 2: the stored previews of the newest photos.
    let states = match source.preview_states(session) {
        Ok(states) => states,
        Err(PreviewsRefused::NotSignedIn | PreviewsRefused::SessionEnded) => {
            out.end = End::SessionEnded;
            return out;
        }
        Err(_) => {
            out.end = End::Gave;
            return out;
        }
    };
    for photo in photos.iter().filter(|photo| !photo.video).take(PREVIEW_PHOTOS) {
        let Some(state) = states.get(&photo.id).filter(|state| state.has_preview) else {
            continue;
        };
        if !wait_while_held(source, session, poll) {
            out.end = End::SessionEnded;
            return out;
        }
        // Never past the cap: what this one adds must fit.
        match source.usage(session) {
            Some((bytes, cap)) if bytes.saturating_add(state.bytes.unwrap_or(0)) > cap => {
                out.end = End::Cap;
                return out;
            }
            _ => {}
        }
        match source.preview(session, &photo.id, state) {
            Ok(()) => out.previews += 1,
            Err(ThumbRefused::NotSignedIn | ThumbRefused::SessionEnded | ThumbRefused::NotYours) => {
                out.end = End::SessionEnded;
                return out;
            }
            Err(ThumbRefused::Offline) => {
                out.end = End::Gave;
                return out;
            }
            Err(_) => {}
        }
    }
    out
}
