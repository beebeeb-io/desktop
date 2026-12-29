//! Thumbnails on the real engine: [`EngineThumbStore`], the one store behind every thumbnail the app draws, and
//! [`EngineThumbs`], the `ThumbSource` of the Files grid. The Photos source (`engine_host/photos.rs`) reads the
//! same store.
//!
//! - A thumbnail: [`Engine::thumbnail_pixels_for`]: the encrypted picture another client stored with the file,
//!   fetched and decrypted in memory by the engine, cut by the engine (the window never crops or scales).
//! - A video's length: [`Engine::video_seconds_for`]: read from the copy on this PC, when there is one. A video
//!   that is online only has no length here (it is never downloaded for it).
//!
//! - A photo the server has no thumbnail for (a HEIC, a camera's RAW) whose copy is on this PC: decoded once by
//!   the confined helper ([`super::media::decode_picture`]), kept sealed by the engine
//!   ([`Engine::keep_local_thumbnail`]) and read from there after that, also after a restart. Never downloaded
//!   for it.
//!
//! Where the pixels live: in this process's memory, in this store, and (a thumbnail made here only) sealed in the
//! engine's thumbnail cache. Nothing else is written to disk, nothing is logged. At most [`MAX_PICTURES`] pictures and [`MAX_BYTES`] of pixels are held; the ones not looked at
//! for longest go first.
//!
//! Whose: everything held belongs to ONE session and account (the stamp). A look under another stamp drops all of
//! it before it answers, on the caller's (the window's) thread; an answer that lands under another stamp is dropped
//! and never stored. So another account never sees a picture of the one before, and neither does the same account
//! after a lock.
//!
//! Thread rule: a look never waits. A draw only says what it wants ([`EngineThumbStore::picture`]); the session of
//! that look is noted with it, on the window's thread. A few workers fetch, in the order the tiles were drawn, and
//! wake the window ([`Engine::wake_host`]) when an answer is here. The open photo's pictures
//! ([`EngineThumbStore::open_picture`]) go to the front of that line and have a worker of their own, so the viewer
//! never waits behind the grid's tiles (win-14). A wish no draw repeated for [`WISH_LIVES`] is for
//! a tile that left the screen: it is dropped unfetched (and one redraw is owed, for a tile that did not leave). A picture some draw still looks at is never dropped for
//! room: when the store is full of those, a new one is not even asked for. A picture that arrives and cannot stay
//! is not reported, and stops further asks for new pictures until there is room again (a held picture is still
//! refreshed): a folder with more pictures than the store holds is not fetched again and again.
//!
//! How old: a file with no picture is asked again after [`ASK_AGAIN_AFTER`]; a fetch that failed (offline, a busy
//! database) owes ONE redraw of its own, [`TRY_AGAIN_AFTER`] later, and if that fails too it is tried again only
//! when something else redraws, never on a timer again, or after a check that changed something
//! ([`EngineThumbStore::ask_again`]); a picture held longer than [`REFRESH_AFTER`] is still shown and fetched
//! again, so a picture of a file that changed does not stay for the session. The Photos source also drops the
//! pictures of a file whose version or time changed in its library ([`EngineThumbStore::drop_file`]).
//!
//! Must not: log an id, a name or a pixel; hand out a picture without comparing the stamp.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use beebeeb_engine::app::photos_api::{ThumbCut, ThumbPixels, ThumbRefused};
use beebeeb_media_protocol::image::MAX_IMAGE_FILE;
use beebeeb_engine::app::{CredentialStores, Engine};
use rune::Pixels;

use super::log;
use super::stamp::{Stamp, stamp};
use crate::frames::global::grid::ThumbSource;

#[cfg(test)]
#[path = "thumbs_tests.rs"]
mod tests;

pub use beebeeb_engine::app::photo_previews_api::MadeUpload;

/// At most this many pictures are held.
pub const MAX_PICTURES: usize = 600;
/// At most this many bytes of pixels are held.
pub const MAX_BYTES: usize = 160 * 1024 * 1024;
/// At most this many wishes wait; one more is not taken (a tile that is still on screen asks again).
pub const MAX_WISHES: usize = 400;
/// How many fetches run at once.
const WORKERS: usize = 6;
/// A file that had no picture is asked again after this.
pub const ASK_AGAIN_AFTER: Duration = Duration::from_secs(60);
/// A fetch that failed for another reason (offline, a busy database) is tried again after this.
pub const TRY_AGAIN_AFTER: Duration = Duration::from_secs(5);
/// A picture held this long is shown and fetched again.
pub const REFRESH_AFTER: Duration = Duration::from_secs(600);
/// A wish no draw repeated for this long is dropped; a picture no draw looked at for this long may go for room.
#[cfg(not(test))]
pub const WISH_LIVES: Duration = Duration::from_secs(2);
/// Tests hold a fetch on its worker: a wish outlives that.
#[cfg(test)]
pub const WISH_LIVES: Duration = Duration::from_secs(20);
/// Wishes last repeated this shortly after each other are of one draw: the last draw's are the tiles on screen now.
const ONE_DRAW: Duration = Duration::from_millis(100);
/// How long an idle worker sleeps before it looks whether the store is still there.
const IDLE: Duration = Duration::from_millis(500);

/// What is wished for of one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Ask {
    Picture(ThumbCut),
    /// A video's length.
    Length,
}

type Key = (String, Ask);

enum Held {
    Picture {
        pixels: Pixels,
        bytes: usize,
        /// When a draw last looked at it.
        used: Instant,
        /// When it was fetched.
        fetched: Instant,
    },
    /// A video's length in seconds.
    Length(u32),
    /// Nothing to show: not asked again before `until`.
    Nothing { until: Instant, again: Again },
}

/// Whether a failure owes a redraw of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Again {
    /// Nothing is owed (no picture exists, or it cannot be read).
    No,
    /// One redraw is owed once `until` has passed.
    Once,
    /// The redraw was given (or the failure came after one): nothing more on a timer.
    Done,
}

#[derive(Default)]
struct Inner {
    /// Whose everything here is.
    stamp: Option<Stamp>,
    held: HashMap<Key, Held>,
    bytes: usize,
    /// What is wished for and not fetched yet, in the order it was first wished, each with the stamp of its look
    /// and when a draw last repeated it.
    wishes: VecDeque<(Key, Stamp, Instant)>,
    in_flight: Vec<Key>,
    workers: usize,
    /// Something arrived since the window last asked.
    arrived: bool,
    /// A picture arrived and could not stay: nothing new is asked until a picture leaves.
    full: bool,
    /// Pictures whose copy on this PC did not decode, by file id, with the version of that copy: not tried again
    /// under this stamp.
    not_made: HashMap<String, i64>,
    /// win-14: the file the viewer has open: its wishes go to the front of the line.
    first: Option<String>,
    /// win-14: the open file's own worker is running.
    lane: bool,
    /// Tests only: the next fetch for this file waits on the first before it asks the engine, and says on the
    /// second that its answer was taken in (or dropped).
    #[cfg(test)]
    next_fetch: Option<(String, std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>)>,
}

impl Inner {
    fn clear(&mut self) {
        self.held.clear();
        self.bytes = 0;
        self.wishes.clear();
        self.in_flight.clear();
        self.not_made.clear();
        self.first = None;
        self.arrived = false;
        self.full = false;
    }

    /// Everything here is `now`'s, or it goes.
    fn look(&mut self, now: &Stamp) {
        if self.stamp.as_ref() != Some(now) {
            self.clear();
            self.stamp = Some(now.clone());
        }
    }

    /// The next wish to fetch: the one wished first of those the last draw repeated, so the tiles a scroll passed by
    /// wait for the ones it came to. A wish no draw repeated for `WISH_LIVES` is for a tile that left the screen:
    /// dropped, unfetched ([`Self::expired`]).
    /// While the store is full, a wish for a picture the key does not hold is dropped too (a held one is refreshed).
    fn next_wish(&mut self, now: Instant) -> Option<(Key, Stamp)> {
        loop {
            let last = self.wishes.iter().map(|(_, _, at)| *at).max()?;
            let next = self.wishes.iter().position(|(_, _, at)| last.duration_since(*at) <= ONE_DRAW)?;
            match self.wishes.remove(next)? {
                (key, _, at) if now.duration_since(at) >= WISH_LIVES => self.expired(&key),
                (key, _, _)
                    if self.full
                        && matches!(key.1, Ask::Picture(_))
                        && !matches!(self.held.get(&key), Some(Held::Picture { .. }))
                        && self.stale(now).is_none() => {}
                (key, stamp, _) => return Some((key, stamp)),
            }
        }
    }

    /// win-14: the next wish of the open file, if one waits at the front of the line (one no draw repeated is
    /// dropped on the way).
    fn next_first(&mut self, now: Instant) -> Option<(Key, Stamp)> {
        loop {
            let (key, _, at) = self.wishes.front()?;
            if self.first.as_deref() != Some(key.0.as_str()) {
                return None;
            }
            let expired = now.duration_since(*at) >= WISH_LIVES;
            let (key, stamp, _) = self.wishes.pop_front()?;
            if !expired {
                return Some((key, stamp));
            }
            self.expired(&key);
        }
    }

    /// A wish was dropped unfetched because no draw repeated it. A window where nothing changes draws nothing, so its
    /// tile may still be on screen behind slow fetches: one redraw is owed, and what is still there is wished for again.
    /// Only for what no fetch answered yet, so an account that cannot be reached does not draw on and on.
    fn expired(&mut self, key: &Key) {
        self.arrived |= !self.held.contains_key(key);
    }

    /// Forgets every "there is none" that owes no redraw, so the next draw asks again. `true`: a picture's was among
    /// them (a video's length this PC cannot say is no reason to draw). The open photo's stay and are due instead: it
    /// is asked again all the same, and its chip does not go back to "Loading preview" for it
    /// ([`EngineThumbStore::busy_for`]).
    fn ask_again(&mut self, now: Instant) -> bool {
        let first = self.first.as_deref();
        let mut pictures = false;
        self.held.retain(|key, held| {
            let Held::Nothing { until, again: Again::No | Again::Done } = held else { return true };
            pictures |= matches!(key.1, Ask::Picture(_));
            *until = now;
            first == Some(key.0.as_str())
        });
        pictures
    }

    /// win-14: does a wish of the open file wait at the front of the line?
    fn first_waits(&self) -> bool {
        self.wishes
            .front()
            .is_some_and(|(key, _, _)| self.first.as_deref() == Some(key.0.as_str()))
    }

    fn pictures(&self) -> usize {
        self.held
            .values()
            .filter(|held| matches!(held, Held::Picture { .. }))
            .count()
    }

    fn over(&self) -> bool {
        self.pictures() > MAX_PICTURES || self.bytes > MAX_BYTES
    }

    /// The picture that goes first for room, of those no draw looked at since `WISH_LIVES` ago: a whole one of a photo
    /// that was open (each takes the room of dozens of tiles, and the grid is where the person goes back to), then the
    /// one not looked at for longest. The whole one of the photo that is open now waits its turn with the tiles: it is
    /// on screen, also when nothing was drawn for a while.
    fn stale(&self, now: Instant) -> Option<Key> {
        self.held
            .iter()
            .filter_map(|(key, held)| match held {
                Held::Picture { used, .. } if now.duration_since(*used) >= WISH_LIVES => {
                    let whole = matches!(key.1, Ask::Picture(ThumbCut::Whole | ThumbCut::WholeMedium))
                        && self.first.as_deref() != Some(key.0.as_str());
                    Some(((!whole, *used), key))
                }
                _ => None,
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, key)| key.clone())
    }

    /// Is there room for one more picture, now or by dropping one no draw looks at any more?
    fn has_room(&self, now: Instant) -> bool {
        (!self.full && self.pictures() < MAX_PICTURES && self.bytes < MAX_BYTES) || self.stale(now).is_some()
    }

    fn drop_picture(&mut self, key: &Key) {
        if let Some(Held::Picture { bytes, .. }) = self.held.remove(key) {
            self.bytes = self.bytes.saturating_sub(bytes);
        }
    }

    /// Back under the caps: the pictures no draw looks at any more go, longest unseen first. `false`: the store
    /// is full of pictures that are looked at, and stays over.
    fn make_room(&mut self, now: Instant) -> bool {
        while self.over() {
            let Some(key) = self.stale(now) else { return false };
            self.drop_picture(&key);
            self.full = false;
        }
        true
    }

    /// The tail of a look: wish for `key` unless it is in flight, already wished (then it lives on), without room,
    /// or the line is full. `shows`: an answer is already held. `true`: a new wish was queued.
    /// win-14: a wish of the open file (`first`) goes to the front of the line instead, and takes the last place of a
    /// full line.
    fn wish(&mut self, key: Key, stamped: Stamp, now: Instant, shows: bool) -> bool {
        if self.in_flight.contains(&key) {
            return false;
        }
        let first = self.first.as_deref() == Some(key.0.as_str());
        // Repeated by this draw: it keeps its place (the open file's: the front) and lives on.
        if let Some(at) = self.wishes.iter().position(|(wished, _, _)| *wished == key) {
            if first && at > 0 {
                let wish = self.wishes.remove(at).expect("the wish just found");
                self.wishes.push_front(wish);
            }
            let wish = if first { self.wishes.front_mut() } else { self.wishes.get_mut(at) };
            if let Some(wish) = wish {
                wish.1 = stamped;
                wish.2 = now;
            }
            // The open file's own worker may have ended while it waited behind the grid.
            return first;
        }
        // No room, and every picture held is still looked at: asking would only push one of those out.
        if !shows && matches!(key.1, Ask::Picture(_)) && !self.has_room(now) {
            return false;
        }
        if first {
            if self.wishes.len() >= MAX_WISHES {
                self.wishes.pop_back();
            }
            self.wishes.push_front((key, stamped, now));
            return true;
        }
        // The line is full: a wish the last draw did not repeat gives way. All of them on screen: this one waits for a
        // later draw.
        if self.wishes.len() >= MAX_WISHES {
            let oldest = self.wishes.iter().enumerate().min_by_key(|(_, (_, _, at))| *at);
            match oldest.map(|(place, (_, _, at))| (place, *at)) {
                Some((place, at)) if now.duration_since(at) > ONE_DRAW => {
                    self.wishes.remove(place);
                }
                _ => return false,
            }
        }
        self.wishes.push_back((key, stamped, now));
        true
    }

    /// Everything held of the file `id` goes; a picture that leaves makes room.
    fn drop_file(&mut self, id: &str) {
        let keys: Vec<Key> = self.held.keys().filter(|key| key.0 == id).cloned().collect();
        for key in keys {
            self.drop_picture(&key);
            self.held.remove(&key);
            self.full = false;
        }
    }

    /// An answer of a fetch that is current is taken in at `at`.
    fn take_in(&mut self, key: Key, answer: Result<Held, ThumbRefused>, at: Instant) {
        match answer {
            Ok(held) => {
                // A refresh replaces what was held; if the newcomer cannot stay, what was held comes back.
                let before = self.held.remove(&key);
                if let Some(Held::Picture { bytes, .. }) = &before {
                    self.bytes = self.bytes.saturating_sub(*bytes);
                }
                let is_picture = matches!(held, Held::Picture { .. });
                if let Held::Picture { bytes, .. } = &held {
                    self.bytes += bytes;
                }
                self.held.insert(key.clone(), held);
                // Full of pictures that are looked at: this one does not stay either, and is not reported.
                if !self.make_room(at) && is_picture {
                    self.drop_picture(&key);
                    if let Some(old @ Held::Picture { .. }) = before {
                        if let Held::Picture { bytes, .. } = &old {
                            self.bytes += bytes;
                        }
                        self.held.insert(key, old);
                    }
                    // After the removal: `drop_picture` does not touch it, and `make_room` may have cleared it.
                    self.full = true;
                    return;
                }
                self.arrived = true;
            }
            // The session is not there for it: nothing is kept, not even "no picture".
            Err(ThumbRefused::NotSignedIn | ThumbRefused::SessionEnded | ThumbRefused::NotYours) => {}
            Err(refused) => {
                // A picture that is held (a refresh that failed) stays.
                if matches!(self.held.get(&key), Some(Held::Picture { .. })) {
                    return;
                }
                let (wait, again) = match refused {
                    ThumbRefused::NoThumbnail | ThumbRefused::Unreadable => (ASK_AGAIN_AFTER, Again::No),
                    _ => match self.held.get(&key) {
                        Some(Held::Nothing {
                            again: Again::Once | Again::Done,
                            ..
                        }) => (TRY_AGAIN_AFTER, Again::Done),
                        _ => (TRY_AGAIN_AFTER, Again::Once),
                    },
                };
                // The open photo says "Loading preview" until it is drawn again: its first "there is none" is an
                // answer. Once: a later one finds this one held.
                self.arrived |=
                    again == Again::No && self.first.as_deref() == Some(key.0.as_str()) && !self.held.contains_key(&key);
                self.held.insert(
                    key,
                    Held::Nothing {
                        until: at + wait,
                        again,
                    },
                );
            }
        }
    }

    /// Every redraw owed by a failure that is due becomes given. `true` if there was one.
    fn retry_due(&mut self, now: Instant) -> bool {
        let mut due = false;
        for held in self.held.values_mut() {
            if let Held::Nothing { until, again } = held
                && *again == Again::Once
                && *until <= now
            {
                *again = Again::Done;
                due = true;
            }
        }
        due
    }

    /// Does a tile's wish wait, or is a fetch for one in flight? A redraw owed by a failure is not an ask.
    fn asking(&self) -> bool {
        !self.wishes.is_empty() || !self.in_flight.is_empty()
    }

    /// Is a redraw owed by a failure that is not given yet?
    fn retry_pending(&self) -> bool {
        self.held
            .values()
            .any(|held| matches!(held, Held::Nothing { again: Again::Once, .. }))
    }
}

/// See the module's doc.
pub struct EngineThumbStore<C: CredentialStores> {
    engine: Arc<Engine<C>>,
    inner: Mutex<Inner>,
    wake: Condvar,
}

impl<C: CredentialStores> EngineThumbStore<C> {
    /// Starts no thread and asks nothing.
    pub fn new(engine: Arc<Engine<C>>) -> Arc<Self> {
        Arc::new(Self {
            engine,
            inner: Mutex::new(Inner::default()),
            wake: Condvar::new(),
        })
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What is held for `key` under the session that is here, and a wish for it when it is missing or old. Never
    /// waits.
    /// `open`: the file is the one the viewer has open (win-14): its wishes go first.
    fn held_or_wish<T>(
        self: &Arc<Self>,
        id: &str,
        ask: Ask,
        open: bool,
        read: impl FnOnce(&Held) -> Option<T>,
    ) -> Option<T> {
        // The session and account of this look, read before anything is handed out.
        let stamped = stamp(&self.engine);
        let mut inner = self.inner();
        inner.look(&stamped);
        if !self.engine.has_session() {
            return None;
        }
        if open && inner.first.as_deref() != Some(id) {
            inner.first = Some(id.to_string());
        }
        let now = Instant::now();
        let key = (id.to_string(), ask);
        let mut answer = None;
        match inner.held.get_mut(&key) {
            Some(Held::Nothing { until, .. }) if *until > now => return None,
            Some(Held::Nothing { .. }) | None => {}
            Some(held) => {
                let fresh = match held {
                    Held::Picture { used, fetched, .. } => {
                        *used = now;
                        now.duration_since(*fetched) < REFRESH_AFTER
                    }
                    _ => true,
                };
                answer = read(held);
                if fresh {
                    return answer;
                }
            }
        }
        if inner.wish(key, stamped, now, answer.is_some()) {
            self.start_workers(&mut inner);
            // The open file's own worker waits at the same bell and takes nothing of the others': woken alone, it would
            // leave their wish lying.
            if open || inner.lane {
                self.wake.notify_all();
            } else {
                self.wake.notify_one();
            }
        }
        answer
    }

    /// The thumbnail of the file `id`, cut as `cut` says, if it is here; otherwise it is wished for, and the window
    /// is woken when it arrives.
    pub fn picture(self: &Arc<Self>, id: &str, cut: ThumbCut) -> Option<Pixels> {
        self.held_or_wish(id, Ask::Picture(cut), false, |held| match held {
            Held::Picture { pixels, .. } => Some(pixels.clone()),
            _ => None,
        })
    }

    /// win-14: [`Self::picture`] for the photo the viewer has open: its wish goes to the front of the line and has a
    /// worker of its own, so it never waits behind the grid's tiles. The last file asked this way is the open one.
    pub fn open_picture(self: &Arc<Self>, id: &str, cut: ThumbCut) -> Option<Pixels> {
        self.held_or_wish(id, Ask::Picture(cut), true, |held| match held {
            Held::Picture { pixels, .. } => Some(pixels.clone()),
            _ => None,
        })
    }

    /// win-14: the thumbnail of the file `id` cut as `cut` says, only if it is held already (the grid's or the
    /// filmstrip's): nothing is wished for.
    pub fn held(&self, id: &str, cut: ThumbCut) -> Option<Pixels> {
        let stamped = stamp(&self.engine);
        let mut inner = self.inner();
        inner.look(&stamped);
        if !self.engine.has_session() {
            return None;
        }
        match inner.held.get_mut(&(id.to_string(), Ask::Picture(cut))) {
            Some(Held::Picture { pixels, used, .. }) => {
                *used = Instant::now();
                Some(pixels.clone())
            }
            _ => None,
        }
    }

    /// The length of the video `id` in seconds, if this PC can say; asked for otherwise.
    pub fn length(self: &Arc<Self>, id: &str) -> Option<u32> {
        self.held_or_wish(id, Ask::Length, false, |held| match held {
            Held::Length(seconds) => Some(*seconds),
            _ => None,
        })
    }

    /// The file `id` changed: what is held of it goes, and is asked for again at the next look.
    pub fn drop_file(&self, id: &str) {
        self.inner().drop_file(id);
    }

    /// Tests only: the next fetch for the file `id` waits, on its worker, before it asks the engine anything, until
    /// the first is sent on; the second says its answer was taken in or dropped.
    #[cfg(test)]
    pub(super) fn hold_next_fetch(&self, id: &str) -> (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>) {
        let ((release, hold), (ended, has_ended)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
        self.inner().next_fetch = Some((id.to_string(), hold, ended));
        (release, has_ended)
    }

    /// Tests only: every picture held was fetched `by` longer ago.
    #[cfg(test)]
    pub(super) fn age_pictures(&self, by: Duration) {
        for held in self.inner().held.values_mut() {
            if let Held::Picture { fetched, .. } = held {
                *fetched = fetched.checked_sub(by).expect("a clock that has run this long");
            }
        }
    }

    /// A check changed something: a picture that was not there may be now. What had none is asked for at the next
    /// draw. `true`: there was such a picture, so a draw is owed.
    pub fn ask_again(&self) -> bool {
        self.inner().ask_again(Instant::now())
    }

    /// Nothing of the session that was here is kept.
    pub fn forget(&self) {
        let mut inner = self.inner();
        inner.clear();
        inner.stamp = None;
    }

    /// Did something arrive since the last call?
    pub fn take_arrived(&self) -> bool {
        let mut inner = self.inner();
        let arrived = std::mem::take(&mut inner.arrived);
        // Both are evaluated: the owed redraws are marked given whether or not something arrived.
        let owed = inner.retry_due(Instant::now());
        arrived | owed
    }

    /// Is something still on its way?
    pub fn busy(&self) -> bool {
        let inner = self.inner();
        !inner.wishes.is_empty() || !inner.in_flight.is_empty() || inner.retry_pending()
    }

    /// Does a tile's wish wait, or is a fetch for one in flight? The background fill (`preview_prefetch.rs`) starts
    /// no fetch while this is so.
    pub fn asking(&self) -> bool {
        self.inner().asking()
    }

    /// dm-225: is a picture of the file `id` itself still on its way (wished, in flight, or a redraw owed)? Other
    /// files' work does not count, and neither does asking again for one that failed before: nobody is told of that
    /// (no redraw is owed when it fails again), so "Loading preview" would stay.
    pub fn busy_for(&self, id: &str) -> bool {
        let inner = self.inner();
        let mine = |key: &Key| {
            key.0 == id
                && matches!(key.1, Ask::Picture(_))
                && !matches!(inner.held.get(key), Some(Held::Nothing { again: Again::Done | Again::No, .. }))
        };
        inner.wishes.iter().any(|(key, _, _)| mine(key))
            || inner.in_flight.iter().any(mine)
            || inner
                .held
                .iter()
                .any(|(key, held)| mine(key) && matches!(held, Held::Nothing { again: Again::Once, .. }))
    }

    fn start_workers(self: &Arc<Self>, inner: &mut Inner) {
        while inner.workers < WORKERS && inner.workers < inner.wishes.len() + inner.in_flight.len() {
            let store = Arc::downgrade(self);
            let started = std::thread::Builder::new()
                .name("thumbnails".into())
                .spawn(move || work(store));
            if started.is_err() {
                log("thumbnails: could not start a worker");
                return;
            }
            inner.workers += 1;
        }
        // win-14: the open file's own worker, so its picture does not wait for the grid's fetches to end.
        if !inner.lane && inner.first_waits() {
            let store = Arc::downgrade(self);
            let started = std::thread::Builder::new()
                .name("thumbnails-open".into())
                .spawn(move || work_first(store));
            if started.is_err() {
                log("thumbnails: could not start a worker");
                return;
            }
            inner.lane = true;
        }
    }

    /// On a worker: the next wish that a draw still repeats, fetched and taken in. `false`: there was none.
    /// `first_only`: only a wish of the open file at the front of the line (win-14).
    fn fetch_one(&self, first_only: bool) -> bool {
        let (key, wished_under) = {
            let mut inner = self.inner();
            let now = Instant::now();
            let wish = if first_only { inner.next_first(now) } else { inner.next_wish(now) };
            let Some(wish) = wish else {
                return false;
            };
            inner.in_flight.push(wish.0.clone());
            wish
        };
        #[cfg(test)]
        let hooks = self.inner().next_fetch.take_if(|(id, _, _)| *id == key.0);
        #[cfg(test)]
        if let Some((_, hold, _)) = &hooks {
            let _ = hold.recv();
        }
        // The session of the look is handed over and the engine decides (with the token copy): a check here
        // could not be. A panic must not leave the wish in flight for good.
        let (id, ask) = (&key.0, key.1);
        let session = wished_under.0;
        // The copy's version when a thumbnail made here from it is to be sent to the server (115).
        let mut to_send: Option<i64> = None;
        let sent_id = key.0.clone();
        let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match ask {
            Ask::Picture(cut) => self
                .engine
                .thumbnail_pixels_for(session, id, cut)
                // No server thumbnail: the one this PC made and kept (079), or made now from the copy here (095).
                .or_else(|refused| match refused {
                    ThumbRefused::NoThumbnail | ThumbRefused::Unreadable => self
                        .made_here(&wished_under, id, server_has_none(refused).then_some(&mut to_send))
                        .map(|whole| cut_made_here(whole, cut))
                        .ok_or(refused),
                    other => Err(other),
                })
                .map(|picture| {
                    let pixels = Pixels::new();
                    let bytes = picture.rgba.len();
                    pixels.set(picture.width, picture.height, picture.rgba.to_vec());
                    let now = Instant::now();
                    Held::Picture {
                        pixels,
                        bytes,
                        used: now,
                        fetched: now,
                    }
                }),
            Ask::Length => match self.engine.video_seconds_for(session, id) {
                Ok(Some(seconds)) => Ok(Held::Length(u32::try_from(seconds).unwrap_or(u32::MAX))),
                // This PC cannot say (online only): asked again later, once a copy may be here.
                Ok(None) => Err(ThumbRefused::NoThumbnail),
                Err(_) => Err(ThumbRefused::NotSignedIn),
            },
        }))
        .unwrap_or_else(|_| {
            log("thumbnails: a fetch ended early");
            Err(ThumbRefused::Failed)
        });
        let mut inner = self.inner();
        inner.in_flight.retain(|flying| *flying != key);
        // Only for the session AND the account of its look, and only while they are still here. The session's
        // turn only moves forward, so a stamp that is current now was current for the whole fetch.
        let now = stamp(&self.engine);
        let current = self.engine.has_session() && wished_under == now && inner.stamp.as_ref() == Some(&now);
        if current {
            let at = Instant::now();
            inner.take_in(key, answer, at);
        }
        drop(inner);
        // After the picture is shown: the thumbnail made here is sent once (115). The engine asks the setting, the
        // metered and battery holds, the pause and the session; a refusal is tried again at a later look.
        if current && let Some(version) = to_send {
            let _ = self.engine.upload_made_thumbnail_for(session, &sent_id, version, true);
        }
        #[cfg(test)]
        if let Some((_, _, ended)) = &hooks {
            let _ = ended.send(());
        }
        if current {
            self.engine.wake_host();
        }
        true
    }
}

/// A worker: fetches while there are wishes; ends once the store is gone or nothing was wished for a while.
fn work<C: CredentialStores>(store: Weak<EngineThumbStore<C>>) {
    loop {
        let Some(store) = store.upgrade() else { return };
        if store.fetch_one(false) {
            continue;
        }
        let inner = store.inner();
        let (mut inner, _) = store
            .wake
            .wait_timeout_while(inner, IDLE, |inner| inner.wishes.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        if inner.wishes.is_empty() {
            inner.workers = inner.workers.saturating_sub(1);
            return;
        }
    }
}

/// win-14: the open file's worker: fetches its wishes while one waits at the front; ends once none came for a while.
fn work_first<C: CredentialStores>(store: Weak<EngineThumbStore<C>>) {
    loop {
        let Some(store) = store.upgrade() else { return };
        if store.fetch_one(true) {
            continue;
        }
        let inner = store.inner();
        let (mut inner, _) = store
            .wake
            .wait_timeout_while(inner, IDLE, |inner| !inner.first_waits())
            .unwrap_or_else(PoisonError::into_inner);
        if !inner.first_waits() {
            inner.lane = false;
            return;
        }
    }
}

/// The longest side of a thumbnail made here.
pub(super) const LOCAL_THUMB_PX: u32 = 512;

impl<C: CredentialStores> EngineThumbStore<C> {
    /// On a worker: the thumbnail this PC made of the file `id`, whole. With a copy of the picture on this PC: the
    /// one kept for the copy's version, else decoded now through the helper and kept. Without a copy here: the one
    /// kept before, whatever its version. Nothing is ever downloaded for this. A copy that did not decode is not
    /// tried again under this stamp (a helper is not started for it at every look).
    fn made_here(&self, wished_under: &Stamp, id: &str, send_version: Option<&mut Option<i64>>) -> Option<ThumbPixels> {
        let session = wished_under.0;
        let copy = match self.engine.local_picture_copy_for(session, id, MAX_IMAGE_FILE) {
            Ok(Some(copy)) => copy,
            _ => return self.engine.local_thumbnail_for(session, id),
        };
        // With a copy here the thumbnail is of the copy's version: when the server had none, it is to be sent.
        if let Some(out) = send_version {
            *out = Some(copy.version);
        }
        if let Some(kept) = self.engine.local_thumbnail_at(session, id, copy.version) {
            return Some(kept);
        }
        if self.inner().not_made.get(id) == Some(&copy.version) {
            return None;
        }
        let bytes = copy.read()?;
        match make_local_thumbnail(&self.engine, session, id, copy.version, &bytes) {
            Ok(made) => Some(made),
            Err(_) => {
                let mut inner = self.inner();
                if inner.stamp.as_ref() == Some(wished_under) {
                    inner.not_made.insert(id.to_string(), copy.version);
                }
                None
            }
        }
    }
}

/// Only "the server has none" lets a thumbnail made here be sent: a stored picture that does not decode
/// (`Unreadable`) is on the server already, and any other refusal says nothing about it.
pub(super) fn server_has_none(refused: ThumbRefused) -> bool {
    refused == ThumbRefused::NoThumbnail
}

/// A photo with no server thumbnail whose bytes are on this PC: decoded through the helper (never in this process)
/// and kept sealed in the engine's cache (079). The caller read `bytes` from the copy here; nothing is downloaded
/// for this. Never logs a name or a byte.
pub fn make_local_thumbnail<C: CredentialStores>(
    engine: &Engine<C>,
    session: beebeeb_engine::account::SessionGeneration,
    file_id: &str,
    version: i64,
    bytes: &[u8],
) -> Result<ThumbPixels, super::media::ImageRefusal> {
    let decoded = super::media::decode_picture(bytes, LOCAL_THUMB_PX)?;
    let pixels = ThumbPixels {
        session,
        width: decoded.width,
        height: decoded.height,
        rgba: decoded.rgba,
    };
    engine
        .keep_local_thumbnail(session, file_id, version, &pixels)
        .map_err(|_| super::media::ImageRefusal::Damaged)?;
    Ok(pixels)
}

/// A thumbnail made here is kept whole; a tile gets the middle of it at the proportions of its cut (the engine cuts
/// a stored picture the same way). A picture whose length does not match its size is handed on as it is.
pub(super) fn cut_made_here(whole: ThumbPixels, cut: ThumbCut) -> ThumbPixels {
    let (w, h) = (whole.width, whole.height);
    let (keep_w, keep_h) = match cut {
        ThumbCut::Whole | ThumbCut::WholeMedium => (w, h),
        ThumbCut::Square | ThumbCut::SquareLarge => (w.min(h), w.min(h)),
        ThumbCut::Strip => {
            let wide = (u64::from(h) * 36 / 52).max(1) as u32;
            if wide <= w {
                (wide, h)
            } else {
                (w, ((u64::from(w) * 52 / 36).max(1) as u32).min(h))
            }
        }
    };
    if (keep_w, keep_h) == (w, h) || whole.rgba.len() as u64 != u64::from(w) * u64::from(h) * 4 {
        return whole;
    }
    let (left, top) = (((w - keep_w) / 2) as usize, ((h - keep_h) / 2) as usize);
    let (row, keep_row) = (w as usize * 4, keep_w as usize * 4);
    let mut rgba = zeroize::Zeroizing::new(Vec::with_capacity(keep_row * keep_h as usize));
    for y in top..top + keep_h as usize {
        let start = y * row + left * 4;
        rgba.extend_from_slice(&whole.rgba[start..start + keep_row]);
    }
    ThumbPixels {
        session: whole.session,
        width: keep_w,
        height: keep_h,
        rgba,
    }
}

/// A video's length as a tile writes it ("0:41").
pub(super) fn length_words(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The Files grid's thumbnails on the real engine. See the module's doc.
pub struct EngineThumbs<C: CredentialStores> {
    store: Arc<EngineThumbStore<C>>,
}

impl<C: CredentialStores> EngineThumbs<C> {
    pub fn new(store: Arc<EngineThumbStore<C>>) -> Self {
        Self { store }
    }
}

impl<C: CredentialStores> ThumbSource for EngineThumbs<C> {
    fn arrived(&self, id: &str) -> bool {
        self.store.picture(id, ThumbCut::Square).is_some()
    }

    fn video_length(&self, id: &str) -> Option<String> {
        self.store.length(id).map(length_words)
    }

    fn pixels(&self, id: &str) -> Option<Pixels> {
        self.store.picture(id, ThumbCut::Square)
    }

    fn release(&self, id: &str) {
        self.store.drop_file(id);
    }

    fn ask_again(&self) -> bool {
        self.store.ask_again()
    }

    fn real(&self) -> bool {
        true
    }

    fn whole(&self, id: &str) -> Option<Pixels> {
        self.store.picture(id, ThumbCut::WholeMedium)
    }
}

// ---- drive-complete-RS-d: thumbnails made from a file's bytes (the viewer's open, the repair) ----------------------

/// macOS: HEIC/HEIF and camera RAW, decoded by the confined Office helper's service (drive-macos-92), never here.
#[cfg(target_os = "macos")]
#[path = "thumbs_mac.rs"]
pub(crate) mod mac;

/// The background fill of the preview store (dm-156).
#[path = "preview_prefetch.rs"]
pub(super) mod prefetch;

/// The longest side the thumbnails' source is decoded at: room for the large thumbnail and a photo preview.
pub const SOURCE_PX: u32 = 2048;

/// A file's picture, decoded on this PC to make its thumbnails from: upright RGBA, its long edge at most
/// [`SOURCE_PX`]. Wiped when dropped; its `Debug` prints sizes only.
pub struct Thumbs {
    pub width: u32,
    pub height: u32,
    pub rgba: zeroize::Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for Thumbs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Thumbs").field("width", &self.width).field("height", &self.height).finish()
    }
}

/// What makes [`Thumbs`] of a file's bytes ([`generate_for`]; a test's stand-in).
pub type Generate = fn(&[u8], &str) -> Option<Thumbs>;

/// THE one way a file's bytes become the picture its thumbnails are made of. `mime`: the file's kind by its name.
/// A picture is decoded in a confined helper, never in this process: by the media helper
/// ([`super::media::decode_picture`]), and on macOS a HEIC/HEIF or camera RAW by the Office helper's service, whose
/// ImageIO reads it (`thumbs_mac.rs`); when that service is not there or cannot, there is no thumbnail (the media
/// helper reads neither). A platform decoder goes behind this function and nowhere else.
/// `None`: not a kind made here, or it did not decode. BLOCKS: the helper; a worker's.
pub fn generate_for(bytes: &[u8], mime: &str) -> Option<Thumbs> {
    if !mime.starts_with("image/") || bytes.is_empty() || bytes.len() as u64 > MAX_IMAGE_FILE {
        return None;
    }
    #[cfg(target_os = "macos")]
    if let Some(kind) = mac::kind_of(mime) {
        return mac::generate(bytes, kind);
    }
    let decoded = super::media::decode_picture(bytes, SOURCE_PX).ok()?;
    if decoded.width == 0 || decoded.height == 0 || decoded.width.max(decoded.height) > SOURCE_PX {
        return None;
    }
    Some(Thumbs {
        width: decoded.width,
        height: decoded.height,
        rgba: decoded.rgba,
    })
}

/// The engine as the thumbnails made from bytes ask it (a test's fake in the tests).
pub trait ThumbMaker: Send + Sync {
    /// [`Engine::server_thumbnail_known_for`]: `Some(false)` the server has none, `Some(true)` it has one.
    fn known(&self, session: beebeeb_engine::account::SessionGeneration, file_id: &str) -> Option<bool>;
    /// Ask Beebeeb: `true` only when it answered that it holds no thumbnail of the file (a 404).
    fn server_has_none(&self, session: beebeeb_engine::account::SessionGeneration, file_id: &str) -> bool;
    /// [`Engine::upload_generated_thumbnails_for`].
    fn send(
        &self,
        session: beebeeb_engine::account::SessionGeneration,
        file_id: &str,
        thumbs: &Thumbs,
        server_404: bool,
    ) -> MadeUpload;
}

impl<C: CredentialStores> ThumbMaker for Engine<C> {
    fn known(&self, session: beebeeb_engine::account::SessionGeneration, file_id: &str) -> Option<bool> {
        self.server_thumbnail_known_for(session, file_id)
    }

    fn server_has_none(&self, session: beebeeb_engine::account::SessionGeneration, file_id: &str) -> bool {
        matches!(
            self.thumbnail_pixels_for(session, file_id, ThumbCut::Whole),
            Err(ThumbRefused::NoThumbnail)
        )
    }

    fn send(
        &self,
        session: beebeeb_engine::account::SessionGeneration,
        file_id: &str,
        thumbs: &Thumbs,
        server_404: bool,
    ) -> MadeUpload {
        let pixels = ThumbPixels {
            session,
            width: thumbs.width,
            height: thumbs.height,
            rgba: thumbs.rgba.clone(),
        };
        self.upload_generated_thumbnails_for(session, file_id, &pixels, server_404)
    }
}

/// A file whose bytes are in memory (opened, previewed, or downloaded by the repair): when it is a picture the server
/// has no thumbnail of, its thumbnails are made from those bytes and sent. `None`: nothing was asked of the engine's
/// send (not a picture, the server has one, it did not decode). A worker's: the network and the helper.
pub fn make_from_bytes<M: ThumbMaker + ?Sized>(
    maker: &M,
    session: beebeeb_engine::account::SessionGeneration,
    file_id: &str,
    mime: &str,
    bytes: &[u8],
    generate: Generate,
) -> Option<MadeUpload> {
    if !mime.starts_with("image/") {
        return None;
    }
    let server_404 = match maker.known(session, file_id) {
        Some(true) => return None,
        Some(false) => false,
        None if maker.server_has_none(session, file_id) => true,
        None => return None,
    };
    let thumbs = generate(bytes, mime)?;
    Some(maker.send(session, file_id, &thumbs, server_404))
}

/// The files whose open is making thumbnails now: one at a time each, at most [`OPEN_AT_ONCE`] in all.
static OPENED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// How many opened files make thumbnails at once.
const OPEN_AT_ONCE: usize = 2;

/// The viewer read the bytes of the file `file_id` for `session`: when it is a picture the server has no thumbnail
/// of (or may have none), its thumbnails are made from a copy of those bytes on a worker of their own and sent, so
/// the viewer's own work does not wait. Never waits on the network here; the copy is wiped when the worker ends.
pub fn after_open<C: CredentialStores + 'static>(
    engine: &Arc<Engine<C>>,
    session: beebeeb_engine::account::SessionGeneration,
    file_id: &str,
    bytes: &[u8],
) {
    if engine.server_thumbnail_known_for(session, file_id) == Some(true) {
        return;
    }
    let Ok(facts) = engine.open_file_facts(file_id) else { return };
    let Some(mime) = beebeeb_engine::drive_v2::model::mime_for_name(&facts.name) else { return };
    if facts.session != session || !mime.starts_with("image/") || bytes.len() as u64 > MAX_IMAGE_FILE {
        return;
    }
    {
        let mut opened = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
        if opened.len() >= OPEN_AT_ONCE || opened.iter().any(|id| id == file_id) {
            return;
        }
        opened.push(file_id.to_string());
    }
    let copy = zeroize::Zeroizing::new(bytes.to_vec());
    let (engine, id) = (engine.clone(), file_id.to_string());
    let started = std::thread::Builder::new().name("thumbnail-on-open".into()).spawn({
        let id = id.clone();
        move || {
            let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                make_from_bytes(&*engine, session, &id, mime, &copy, generate_for)
            }));
            drop(copy);
            OPENED.lock().unwrap_or_else(PoisonError::into_inner).retain(|opened| *opened != id);
            if matches!(made, Ok(Some(MadeUpload::Sent))) {
                engine.wake_host();
            }
        }
    });
    if started.is_err() {
        OPENED.lock().unwrap_or_else(PoisonError::into_inner).retain(|opened| *opened != id);
        log("thumbnails: could not start the open's worker");
    }
}
