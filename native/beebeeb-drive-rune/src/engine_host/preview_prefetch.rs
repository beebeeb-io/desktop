//! The background fill of the preview store (dm-156): started when the Photos library is read, it keeps in the
//! store the medium thumbnails of the whole library, newest first, then the stored previews (the Preview slot) of the
//! newest [`PREVIEW_PHOTOS`] photos, so the Photos view draws from disk and does not fetch each time.
//!
//! - One worker at a time, on its own thread. It works for ONE session: when the session moves on (a lock, a
//!   sign-out, another sign-in) it stops at the next picture.
//! - It waits while sync is paused or the connection is metered (the engine's own hold), and goes on after.
//! - It stops for good at the store's cap: it never evicts a picture to make room for another.
//! - It reads the store first: a picture kept for the version in hand is not fetched again.
//! - It yields to the grid: it starts no fetch while a tile's wish waits or is in flight (fixall C4). It fetches at most
//!   [`LANES`] thumbnails side by side.
//! - A pass that ended `Done` or `Cap` is not run again for the same session and the same library: a library read
//!   after every sync check does not walk the store again (fixall C4).
//!
//! Included from `thumbs.rs` (`#[path]`, as `thumbs_mac.rs` is). Must not: log an id, a name or a byte (counts only).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::photo_previews_api::PreviewsRefused;
use beebeeb_engine::app::photos_api::{ThumbCut, ThumbRefused};
use beebeeb_engine::app::{CredentialStores, Engine};
use beebeeb_engine::photo_previews::PreviewState;
use beebeeb_engine::preview_store::PictureSlot;

use super::super::log;

/// How many of the newest photos get a stored preview.
pub const PREVIEW_PHOTOS: usize = 500;
/// How long the worker waits before it looks again while it is held (paused, metered).
const HELD_POLL: Duration = Duration::from_secs(5);
/// How often the store's size is read in the medium phase.
const USAGE_EVERY: usize = 16;

/// Fetches the fill may make per minute: a quarter of the server's per-user budget. The server's global backstop
/// is 6000 requests per 60 s per user (`repos/server/beebeeb-api/src/router.rs`, "GLOBAL backstop", decision 0794,
/// `rate_limit_by_user`); 6000 / 4 = 1500, which leaves the rest to the viewer and the Settings pane.
pub const FETCHES_PER_MINUTE: usize = 1500;
/// The length of the budget's window.
const WINDOW: Duration = Duration::from_secs(60);
/// The longest the phase stops after a 429, whatever its Retry-After says.
const RATE_WAIT_MAX: Duration = Duration::from_secs(600);
/// Refusals by 429 in a row that end the fill for this session.
const RATE_RUN: usize = 3;
/// A log line per this many photos.
const LOG_EVERY: usize = 1000;
/// How long the fill waits before it asks again whether the grid still wants something.
const GRID_POLL: Duration = Duration::from_millis(50);
/// How many thumbnails the fill fetches side by side. The budget and the grid's turn hold for them together.
const LANES: usize = 3;

/// The clock of the fill: a seam so the pacing is tested with no sleep.
pub trait Clock {
    /// Time since some fixed start.
    fn now(&self) -> Duration;
    fn sleep(&self, d: Duration);
}

/// The real clock.
pub struct SystemClock(Instant);

impl SystemClock {
    pub fn new() -> Self {
        SystemClock(Instant::now())
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// What the fill needs of the engine: a seam so the stop conditions can be tested with no network.
pub trait FillSource: Send + Sync + 'static {
    /// `session` is still the session in memory.
    fn session_is(&self, session: SessionGeneration) -> bool;
    /// Sync is paused, or the connection is metered.
    fn held(&self) -> bool;
    /// The medium thumbnail of `id` is in the store already: asking for it costs no request. Must NOT open, decrypt or
    /// touch the entry: only a user's view touches (it is the store's LRU order).
    fn medium_stored(&self, _session: SessionGeneration, _id: &str) -> bool {
        false
    }
    /// C2: the server is known to hold no medium thumbnail of `id` (the row's flag, or a 404 earlier this session):
    /// nothing to fetch, so no request and no budget.
    fn medium_absent(&self, _session: SessionGeneration, _id: &str) -> bool {
        false
    }
    /// The stored preview of `id` is in the store already.
    fn preview_stored(&self, _session: SessionGeneration, _id: &str) -> bool {
        false
    }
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
        self.is_paused()
            || beebeeb_engine::power::hold_now(metered_setting(), &beebeeb_engine::power::SystemPower).is_some()
    }
    fn medium_stored(&self, session: SessionGeneration, id: &str) -> bool {
        self.picture_is_stored_for(session, id, PictureSlot::Medium)
    }
    fn medium_absent(&self, session: SessionGeneration, id: &str) -> bool {
        self.medium_thumbnail_known_absent_for(session, id)
    }
    fn preview_stored(&self, session: SessionGeneration, id: &str) -> bool {
        self.picture_is_stored_for(session, id, PictureSlot::Preview)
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
        self.preview_store_usage_for(session)
            .map(|usage| (usage.bytes, usage.cap_bytes))
    }
}

/// The metered setting of this PC. The fill asks per photo: the settings file is read and parsed at most once per
/// [`HELD_POLL`], so a change of the setting reaches the fill within that time.
fn metered_setting() -> Option<bool> {
    static READ: Mutex<Option<(Instant, Option<bool>)>> = Mutex::new(None);
    let mut read = READ.lock().unwrap_or_else(PoisonError::into_inner);
    match *read {
        Some((at, metered)) if at.elapsed() < HELD_POLL => metered,
        _ => {
            let metered = beebeeb_engine::config::DesktopConfig::load_for(crate::shell::identity::engine_identity())
                .ok()
                .and_then(|config| config.metered);
            *read = Some((Instant::now(), metered));
            metered
        }
    }
}

/// How long a finished pass over an unchanged library holds off the next one. The mark does not see the server's
/// preview states (`has_preview`), which phase 2 depends on, so a pass is made again after this long even when no
/// photo changed (a preview the server made meanwhile is fetched then). Phase 1 of that pass only checks the store.
const RECHECK_AFTER: Duration = Duration::from_secs(600);

/// The passes of the fill: one worker at a time, and no second pass over a library a pass already finished.
#[derive(Default)]
struct Passes {
    /// The session a worker runs for, if one runs: one worker, whatever the number of library reads.
    running: Option<SessionGeneration>,
    /// The session and the library ([`library_mark`]) of the last pass that ended with nothing left to do, and when.
    finished: Option<(SessionGeneration, u64, Instant)>,
    /// Counts the resets ([`forget_finished`]): a pass that began before one does not latch when it ends.
    epoch: u64,
    /// The epoch the running worker began in.
    began_in: u64,
}

impl Passes {
    const fn new() -> Self {
        Passes {
            running: None,
            finished: None,
            epoch: 0,
            began_in: 0,
        }
    }

    /// A library read asks for a pass over the library `mark` for `session`. `true`: a worker is to start.
    /// `false`: one runs for the session, or a pass over this very library ended `Done` or `Cap` in it lately.
    fn begin(&mut self, session: SessionGeneration, mark: u64) -> bool {
        self.begin_at(session, mark, Instant::now())
    }

    fn would_begin(&self, session: SessionGeneration, mark: u64, now: Instant) -> bool {
        let latched = matches!(self.finished, Some((s, m, at))
            if s == session && m == mark && now.saturating_duration_since(at) < RECHECK_AFTER);
        self.running != Some(session) && !latched
    }

    fn begin_at(&mut self, session: SessionGeneration, mark: u64, now: Instant) -> bool {
        if !self.would_begin(session, mark, now) {
            return false;
        }
        self.running = Some(session);
        self.began_in = self.epoch;
        true
    }

    /// The worker of `session` over the library `mark` ended (`None`: it did not get to an end). `retry`: some of
    /// its fetches were refused in a way that asking again may mend (`Failed`): the library is not finished.
    fn ended(&mut self, session: SessionGeneration, mark: u64, end: Option<End>, retry: bool) {
        self.ended_at(session, mark, end, retry, Instant::now());
    }

    fn ended_at(&mut self, session: SessionGeneration, mark: u64, end: Option<End>, retry: bool, now: Instant) {
        let own = self.running == Some(session);
        if own {
            self.running = None;
        }
        // Gave and SessionEnded left work: the next library read starts it again.
        if matches!(end, Some(End::Done | End::Cap)) && !retry && own && self.began_in == self.epoch {
            self.finished = Some((session, mark, now));
        }
    }

    fn forget_finished(&mut self) {
        self.finished = None;
        self.epoch += 1;
    }
}

/// The previews were cleared or their cap changed: what a finished pass found stored or at the cap is no longer so,
/// the next library read starts a pass again.
pub fn forget_finished() {
    PASSES.lock().unwrap_or_else(PoisonError::into_inner).forget_finished();
}

static PASSES: Mutex<Passes> = Mutex::new(Passes::new());

/// A photo of the library as the fill needs it.
#[derive(Clone, Debug)]
pub struct FillPhoto {
    pub id: String,
    pub video: bool,
}

/// One number for a library: `rows` are what a pass depends on of each photo (its id and what says its version).
/// Two reads with the same rows (in any order) give the same number; it is kept in memory only. The rows are not
/// collected or sorted: each is hashed alone and the hashes are added, so a read that follows every sync check
/// computes it with no copy of the library.
pub fn library_mark<T: std::hash::Hash>(rows: impl IntoIterator<Item = T>) -> u64 {
    use std::hash::Hasher;
    let mut sum = 0u64;
    let mut n = 0usize;
    for row in rows {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        row.hash(&mut hasher);
        sum = sum.wrapping_add(hasher.finish());
        n += 1;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write_u64(sum);
    hasher.write_usize(n);
    hasher.finish()
}

/// Whether [`start`] would start a worker for the library `mark` now: nothing runs for `session` and no pass over
/// this library finished lately. A read of the state only; the caller builds the (sorted) list of photos only then.
pub fn wanted(session: SessionGeneration, mark: u64) -> bool {
    let passes = PASSES.lock().unwrap_or_else(PoisonError::into_inner);
    passes.would_begin(session, mark, Instant::now())
}

/// Starts the fill over `photos` (newest first) for `session`, unless one already runs for that session or a pass
/// over this library (`mark`, see [`library_mark`]) already ended `Done` or `Cap` in it. `grid`: a tile's wish
/// waits or is in flight; the fill starts no fetch while it says so. Never waits.
pub fn start<S: FillSource>(
    source: std::sync::Arc<S>,
    session: SessionGeneration,
    photos: Vec<FillPhoto>,
    mark: u64,
    grid: impl Fn() -> bool + Send + 'static,
) {
    // The Photos source's own tests count the requests of a look: the fill is not started under test.
    if cfg!(test) {
        return;
    }
    if photos.is_empty() || !PASSES.lock().unwrap_or_else(PoisonError::into_inner).begin(session, mark) {
        return;
    }
    let started = std::thread::Builder::new().name("preview-fill".into()).spawn(move || {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fill_yielding(
                &*source,
                session,
                &photos,
                HELD_POLL,
                &SystemClock::new(),
                FETCHES_PER_MINUTE,
                &grid,
                LANES,
            )
        }));
        PASSES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ended(
                session,
                mark,
                done.as_ref().ok().map(|done| done.end),
                done.as_ref().is_ok_and(|done| done.refused.contains_key(ThumbRefused::Failed.kind())),
            );
        if let Ok(done) = done {
            log(format!(
                "preview fill: {} thumbnails, {} previews, {} already kept, refused [{}], {:?}",
                done.thumbnails,
                done.previews,
                done.kept,
                refused_line(&done.refused),
                done.end
            ));
        }
    });
    if started.is_err() {
        PASSES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ended(session, mark, None, false);
        log("preview fill: could not start the worker");
    }
}

/// The newest photos while nobody opened Photos yet: their medium thumbnails go into the store, so the first look draws from disk.
/// One after another, and not while sync is paused, the connection is metered or battery saver is on. Never waits.
pub fn start_first<S: FillSource>(source: std::sync::Arc<S>, session: SessionGeneration, photos: Vec<String>) {
    // The Photos source's own tests count the requests of a look: nothing is started under test.
    if cfg!(test) || photos.is_empty() {
        return;
    }
    let started = std::thread::Builder::new().name("preview-first".into()).spawn(move || {
        let n = first_screen(&*source, session, &photos);
        log(format!("preview: {n} thumbnails of the first screen"));
    });
    if started.is_err() {
        log("preview: could not start the worker");
    }
}

/// How many of `photos` were fetched and kept. Ends at the first refusal that is not this one picture's.
fn first_screen<S: FillSource>(source: &S, session: SessionGeneration, photos: &[String]) -> usize {
    let mut kept = 0;
    for id in photos {
        if !source.session_is(session) || source.held() {
            break;
        }
        if source.medium_stored(session, id) || source.medium_absent(session, id) {
            continue;
        }
        match source.medium(session, id) {
            Ok(()) => kept += 1,
            Err(ThumbRefused::NoThumbnail | ThumbRefused::Unreadable) => {}
            Err(_) => break,
        }
    }
    kept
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
    /// The connection or the account refused in a way that will not change by asking again, or the server's 429
    /// came three times in a row.
    Gave,
}

/// What a fill did.
#[derive(Debug)]
pub struct Filled {
    /// Fetched and kept.
    pub thumbnails: usize,
    pub previews: usize,
    /// Already in the store: no request, no budget.
    pub kept: usize,
    /// Refusals by kind (a fixed word each).
    pub refused: BTreeMap<&'static str, usize>,
    pub end: End,
}

fn refused_line(refused: &BTreeMap<&'static str, usize>) -> String {
    refused
        .iter()
        .map(|(kind, n)| format!("{kind} {n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The request budget: at most `per_minute` fetches in any `WINDOW`.
struct Budget<'a> {
    clock: &'a dyn Clock,
    per_minute: usize,
    at: VecDeque<Duration>,
    /// Refusals by 429 in a row (any other outcome resets it).
    rate_run: usize,
}

impl Budget<'_> {
    /// Waits (on the clock) until one more fetch fits, then books it.
    fn spend(&mut self) {
        let limit = self.per_minute.max(1);
        loop {
            let now = self.clock.now();
            while self.at.front().is_some_and(|t| now.saturating_sub(*t) >= WINDOW) {
                self.at.pop_front();
            }
            if self.at.len() < limit {
                self.at.push_back(now);
                return;
            }
            let oldest = *self.at.front().expect("a full window has an oldest");
            self.clock
                .sleep((oldest + WINDOW).saturating_sub(now).max(Duration::from_millis(1)));
        }
    }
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

/// How one fetch went, for the phase loops.
enum Step {
    Next,
    End(End),
}

/// Sleeps `wait` (a 429's Retry-After, at least a second, at most `RATE_WAIT_MAX`) on the clock in short slices, so a session that ends cuts it short. `false`: it ended.
fn back_off<S: FillSource>(source: &S, session: SessionGeneration, clock: &dyn Clock, wait: Duration) -> bool {
    const SLICE: Duration = Duration::from_secs(1);
    let until = clock.now() + wait.clamp(SLICE, RATE_WAIT_MAX);
    loop {
        if !source.session_is(session) {
            return false;
        }
        let now = clock.now();
        if now >= until {
            return true;
        }
        clock.sleep(SLICE.min(until - now));
    }
}

/// Waits (on the clock) while the grid has a wish waiting or a fetch in flight. `false`: the session ended meanwhile.
fn wait_for_grid<S: FillSource>(
    source: &S,
    session: SessionGeneration,
    clock: &dyn Clock,
    grid: &dyn Fn() -> bool,
) -> bool {
    while grid() {
        if !source.session_is(session) {
            return false;
        }
        clock.sleep(GRID_POLL);
    }
    true
}

/// Runs one fetch with the budget, the grid's turn and the 429 rule. `stored`: it is in the store already: no budget,
/// no request, and `fetch` is not called (it would open and touch the entry).
#[allow(clippy::too_many_arguments)]
fn step<S: FillSource>(
    source: &S,
    session: SessionGeneration,
    out: &mut Filled,
    budget: &mut Budget<'_>,
    grid: &dyn Fn() -> bool,
    stored: bool,
    fetch: impl FnOnce() -> Result<(), ThumbRefused>,
    count: fn(&mut Filled),
) -> Step {
    if stored {
        budget.rate_run = 0;
        out.kept += 1;
        return Step::Next;
    }
    budget.spend();
    // The grid first: nothing is fetched here while a tile on screen waits for its picture.
    if !wait_for_grid(source, session, budget.clock, grid) {
        return Step::End(End::SessionEnded);
    }
    answered(source, session, out, budget, fetch(), count)
}

/// What one fetch answered: the counts, the 429 rule, and whether the fill ends for it.
fn answered<S: FillSource>(
    source: &S,
    session: SessionGeneration,
    out: &mut Filled,
    budget: &mut Budget<'_>,
    answer: Result<(), ThumbRefused>,
    count: fn(&mut Filled),
) -> Step {
    match answer {
        Ok(()) => {
            budget.rate_run = 0;
            count(out);
            Step::Next
        }
        Err(ThumbRefused::NotSignedIn | ThumbRefused::SessionEnded | ThumbRefused::NotYours) => {
            Step::End(End::SessionEnded)
        }
        // Offline: nothing more to fetch now; a later library read starts it again.
        Err(ThumbRefused::Offline) => Step::End(End::Gave),
        Err(refused) => {
            *out.refused.entry(refused.kind()).or_insert(0) += 1;
            if let ThumbRefused::RateLimited { retry_after } = refused {
                budget.rate_run += 1;
                if budget.rate_run >= RATE_RUN {
                    return Step::End(End::Gave);
                }
                if !back_off(source, session, budget.clock, retry_after) {
                    return Step::End(End::SessionEnded);
                }
            } else {
                // One picture that is not there or not readable does not stop the rest.
                budget.rate_run = 0;
            }
            Step::Next
        }
    }
}

/// Fetches the thumbnails of `batch` side by side and takes the answers in their order.
fn fetch_batch<S: FillSource>(
    source: &S,
    session: SessionGeneration,
    out: &mut Filled,
    budget: &mut Budget<'_>,
    grid: &dyn Fn() -> bool,
    batch: &mut Vec<&FillPhoto>,
) -> Step {
    for _ in 0..batch.len() {
        budget.spend();
    }
    // The grid first: nothing is fetched here while a tile on screen waits for its picture.
    if !wait_for_grid(source, session, budget.clock, grid) {
        return Step::End(End::SessionEnded);
    }
    let photos = std::mem::take(batch);
    let answers: Vec<Result<(), ThumbRefused>> = match photos[..] {
        [only] => vec![source.medium(session, &only.id)],
        _ => std::thread::scope(|scope| {
            let asked: Vec<_> = photos
                .iter()
                .map(|photo| scope.spawn(move || source.medium(session, &photo.id)))
                .collect();
            asked
                .into_iter()
                .map(|asked| asked.join().unwrap_or(Err(ThumbRefused::Failed)))
                .collect()
        }),
    };
    // Three 429s of one batch are one refusal of the server, not three in a row.
    let mut waited = false;
    for answer in answers {
        if let Err(refused @ ThumbRefused::RateLimited { .. }) = answer
            && std::mem::replace(&mut waited, true)
        {
            *out.refused.entry(refused.kind()).or_insert(0) += 1;
            continue;
        }
        if let Step::End(end) = answered(source, session, out, budget, answer, |out| out.thumbnails += 1) {
            return Step::End(end);
        }
    }
    Step::Next
}

fn progress_line(out: &Filled, n: usize) {
    log(format!(
        "preview fill: {n} photos, {} thumbnails, {} previews, {} already kept, refused [{}]",
        out.thumbnails,
        out.previews,
        out.kept,
        refused_line(&out.refused)
    ));
}

/// The fill itself, on the calling thread. `photos` newest first; at most `per_minute` fetches a minute on `clock`.
/// [`fill_paced`] on the real clock at [`FETCHES_PER_MINUTE`]. Tests only: the app's fill is [`fill_yielding`].
#[cfg(test)]
pub fn fill<S: FillSource>(source: &S, session: SessionGeneration, photos: &[FillPhoto], poll: Duration) -> Filled {
    fill_paced(source, session, photos, poll, &SystemClock::new(), FETCHES_PER_MINUTE)
}

/// The fill with a grid that never asks. Tests only.
#[cfg(test)]
pub fn fill_paced<S: FillSource>(
    source: &S,
    session: SessionGeneration,
    photos: &[FillPhoto],
    poll: Duration,
    clock: &dyn Clock,
    per_minute: usize,
) -> Filled {
    fill_yielding(source, session, photos, poll, clock, per_minute, &|| false, 1)
}

/// The fill itself. `grid`: a tile's wish waits or is in flight; no fetch is started while it says so. `lanes`: how many
/// thumbnails are fetched side by side.
#[allow(clippy::too_many_arguments)]
pub fn fill_yielding<S: FillSource>(
    source: &S,
    session: SessionGeneration,
    photos: &[FillPhoto],
    poll: Duration,
    clock: &dyn Clock,
    per_minute: usize,
    grid: &dyn Fn() -> bool,
    lanes: usize,
) -> Filled {
    let mut out = Filled {
        thumbnails: 0,
        previews: 0,
        kept: 0,
        refused: BTreeMap::new(),
        end: End::Done,
    };
    let mut budget = Budget {
        clock,
        per_minute,
        at: VecDeque::new(),
        rate_run: 0,
    };
    let at_cap = |source: &S| source.usage(session).is_some_and(|(bytes, cap)| bytes >= cap);
    // Phase 1: the medium thumbnail of every photo and video.
    let mut batch: Vec<&FillPhoto> = Vec::with_capacity(lanes);
    for (n, photo) in photos.iter().enumerate() {
        if !wait_while_held(source, session, poll) {
            out.end = End::SessionEnded;
            return out;
        }
        if n % USAGE_EVERY == 0 && at_cap(source) {
            out.end = End::Cap;
            return out;
        }
        if n > 0 && n % LOG_EVERY == 0 {
            progress_line(&out, n);
        }
        let stored = source.medium_stored(session, &photo.id);
        // C2: the server has none of it: counted as the refusal it would be, with no request and no budget slot.
        if !stored && source.medium_absent(session, &photo.id) {
            *out.refused.entry(ThumbRefused::NoThumbnail.kind()).or_insert(0) += 1;
            continue;
        }
        if stored {
            budget.rate_run = 0;
            out.kept += 1;
            continue;
        }
        batch.push(photo);
        if batch.len() >= lanes.max(1)
            && let Step::End(end) = fetch_batch(source, session, &mut out, &mut budget, grid, &mut batch)
        {
            out.end = end;
            return out;
        }
    }
    if !batch.is_empty()
        && let Step::End(end) = fetch_batch(source, session, &mut out, &mut budget, grid, &mut batch)
    {
        out.end = end;
        return out;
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
        let stored = source.preview_stored(session, &photo.id);
        if let Step::End(end) = step(
            source,
            session,
            &mut out,
            &mut budget,
            grid,
            stored,
            || source.preview(session, &photo.id, state),
            |out| out.previews += 1,
        ) {
            out.end = end;
            return out;
        }
    }
    progress_line(&out, photos.len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    struct FakeClock(AtomicU64);
    impl Clock for FakeClock {
        fn now(&self) -> Duration {
            Duration::from_millis(self.0.load(Ordering::SeqCst))
        }
        fn sleep(&self, d: Duration) {
            self.0.fetch_add(d.as_millis() as u64, Ordering::SeqCst);
        }
    }

    /// Records the fake time of each fetch.
    struct Fake<'c> {
        clock: &'c FakeClock,
        stored: HashSet<String>,
        /// Photos the server is known to hold no medium thumbnail of.
        absent: HashSet<String>,
        /// Fetches from this one on answer with the refusal.
        refuse_from: usize,
        refuse_with: ThumbRefused,
        /// The session ends after this many `session_is` calls.
        session_calls: AtomicUsize,
        session_ends_at: usize,
        /// Entries a fetch opened (and so would have touched).
        opened: AtomicUsize,
        calls: AtomicUsize,
        times: Mutex<Vec<Duration>>,
    }

    impl Fake<'_> {
        fn new(clock: &FakeClock) -> Fake<'_> {
            Fake {
                clock,
                stored: HashSet::new(),
                absent: HashSet::new(),
                refuse_from: usize::MAX,
                refuse_with: ThumbRefused::RateLimited { retry_after: RATE_WAIT },
                session_calls: AtomicUsize::new(0),
                session_ends_at: usize::MAX,
                opened: AtomicUsize::new(0),
                calls: AtomicUsize::new(0),
                times: Mutex::new(Vec::new()),
            }
        }
    }

    // FillSource is 'static: the clock is leaked (see `clock`).
    impl FillSource for Fake<'static> {
        fn session_is(&self, _: SessionGeneration) -> bool {
            self.session_calls.fetch_add(1, Ordering::SeqCst) < self.session_ends_at
        }
        fn held(&self) -> bool {
            false
        }
        fn medium_stored(&self, _: SessionGeneration, id: &str) -> bool {
            self.stored.contains(id)
        }
        fn medium_absent(&self, _: SessionGeneration, id: &str) -> bool {
            self.absent.contains(id)
        }
        fn preview_stored(&self, _: SessionGeneration, _: &str) -> bool {
            false
        }
        fn medium(&self, _: SessionGeneration, id: &str) -> Result<(), ThumbRefused> {
            if self.stored.contains(id) {
                self.opened.fetch_add(1, Ordering::SeqCst);
                return Ok(());
            }
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            self.times.lock().unwrap().push(self.clock.now());
            if n >= self.refuse_from {
                Err(self.refuse_with)
            } else {
                Ok(())
            }
        }
        fn preview_states(&self, _: SessionGeneration) -> Result<HashMap<String, PreviewState>, PreviewsRefused> {
            Ok(HashMap::new())
        }
        fn preview(&self, _: SessionGeneration, _: &str, _: &PreviewState) -> Result<(), ThumbRefused> {
            Ok(())
        }
        fn usage(&self, _: SessionGeneration) -> Option<(u64, u64)> {
            None
        }
    }

    fn photos(n: usize) -> Vec<FillPhoto> {
        (0..n)
            .map(|i| FillPhoto {
                id: format!("p{i}"),
                video: false,
            })
            .collect()
    }

    /// A leaked clock, so the fake is 'static as the trait asks.
    fn clock() -> &'static FakeClock {
        Box::leak(Box::new(FakeClock(AtomicU64::new(0))))
    }

    fn session() -> SessionGeneration {
        SessionGeneration::for_test(1)
    }

    /// The test's wait: what a 429 with Retry-After 5 asks.
    const RATE_WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn six_hundred_photos_at_sixty_a_minute_ask_at_most_sixty_in_the_first_minute() {
        let clock = clock();
        let fake = Fake::new(clock);
        let out = fill_paced(&fake, session(), &photos(600), Duration::ZERO, clock, 60);
        assert_eq!(out.end, End::Done);
        assert_eq!(out.thumbnails, 600);
        let times = fake.times.lock().unwrap();
        assert_eq!(times.iter().filter(|t| **t < WINDOW).count(), 60);
        // Any sliding minute holds at most 60.
        for (i, t) in times.iter().enumerate() {
            assert!(times.iter().skip(i).take_while(|u| **u - *t < WINDOW).count() <= 60);
        }
    }

    #[test]
    fn a_429_stops_the_phase_for_the_wait_and_it_goes_on() {
        let clock = clock();
        // Fetches from the second on are refused: two in a row, under three, so the fill waits twice and ends Done.
        let fake = Fake {
            refuse_from: 1,
            ..Fake::new(clock)
        };
        let out = fill_paced(&fake, session(), &photos(3), Duration::ZERO, clock, 1000);
        assert_eq!(out.end, End::Done);
        assert_eq!(out.refused.get("rate limited"), Some(&2));
        assert_eq!(clock.now(), RATE_WAIT * 2);
    }

    #[test]
    fn three_429_in_a_row_end_the_fill_as_gave() {
        let clock = clock();
        let fake = Fake {
            refuse_from: 1,
            ..Fake::new(clock)
        };
        let out = fill_paced(&fake, session(), &photos(50), Duration::ZERO, clock, 1000);
        assert_eq!(out.end, End::Gave);
        assert_eq!(out.refused.get("rate limited"), Some(&3));
        assert_eq!(fake.calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn stored_pictures_cost_no_budget() {
        let clock = clock();
        let mut fake = Fake::new(clock);
        fake.stored = (0..600).map(|i| format!("p{i}")).collect();
        let out = fill_paced(&fake, session(), &photos(600), Duration::ZERO, clock, 1);
        assert_eq!(out.end, End::Done);
        assert_eq!(out.kept, 600);
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
        assert_eq!(clock.now(), Duration::ZERO);
    }

    /// C2: a pass over photos the server has no thumbnail of asks nothing and waits for no budget; they are counted
    /// as refused, by kind, in the fill's line.
    #[test]
    fn c2_photos_known_to_have_no_thumbnail_cost_no_request_and_no_budget() {
        let clock = clock();
        let mut fake = Fake::new(clock);
        fake.absent = (0..500).map(|i| format!("p{i}")).collect();
        // One fetch a minute: the 100 that are asked for take 99 minutes, and the 500 known ones none.
        let out = fill_paced(&fake, session(), &photos(600), Duration::ZERO, clock, 1);
        assert_eq!(out.end, End::Done);
        assert_eq!(fake.calls.load(Ordering::SeqCst), 100, "only the photos not known to have none are asked");
        assert_eq!(out.thumbnails, 100);
        assert_eq!(out.refused.get("no thumbnail"), Some(&500));
        assert_eq!(clock.now(), WINDOW * 99);
    }

    #[test]
    fn a_fill_over_stored_entries_never_calls_the_fetch_that_opens_them() {
        let clock = clock();
        let mut fake = Fake::new(clock);
        fake.stored = (0..100).map(|i| format!("p{i}")).collect();
        let out = fill_paced(&fake, session(), &photos(100), Duration::ZERO, clock, 1000);
        assert_eq!(out.kept, 100);
        assert_eq!(fake.opened.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn three_transport_failures_do_not_end_the_fill_and_no_one_backs_off() {
        let clock = clock();
        let fake = Fake {
            refuse_from: 0,
            refuse_with: ThumbRefused::Failed,
            ..Fake::new(clock)
        };
        let out = fill_paced(&fake, session(), &photos(10), Duration::ZERO, clock, 1000);
        assert_eq!(out.end, End::Done);
        assert_eq!(out.refused.get("failed"), Some(&10));
        assert_eq!(fake.calls.load(Ordering::SeqCst), 10);
        assert_eq!(clock.now(), Duration::ZERO);
    }

    // ---- fixall C4: the grid's turn, and no second pass over a finished library ----

    #[test]
    fn no_fetch_starts_while_the_grid_asks_and_the_fill_goes_on_after() {
        let clock = clock();
        let fake = Fake::new(clock);
        // A tile's wish waits (or is in flight) for the first three seconds.
        let busy_until = Duration::from_secs(3);
        let grid = || clock.now() < busy_until;
        let out = fill_yielding(&fake, session(), &photos(20), Duration::ZERO, clock, 1000, &grid, 1);
        assert_eq!((out.thumbnails, out.end), (20, End::Done));
        let times = fake.times.lock().unwrap();
        assert_eq!(
            times.iter().filter(|t| **t < busy_until).count(),
            0,
            "fetches started while the grid asked"
        );
    }

    #[test]
    fn the_grid_asking_again_mid_pass_stops_the_fill_until_it_is_served() {
        let clock = clock();
        let fake = Fake::new(clock);
        // The grid asks once five fetches were made, for two seconds from then on.
        let from: Mutex<Option<Duration>> = Mutex::new(None);
        let grid = || {
            if fake.calls.load(Ordering::SeqCst) < 5 {
                return false;
            }
            let from = *from.lock().unwrap().get_or_insert(clock.now());
            clock.now() < from + Duration::from_secs(2)
        };
        let out = fill_yielding(&fake, session(), &photos(10), Duration::ZERO, clock, 1000, &grid, 1);
        assert_eq!((out.thumbnails, out.end), (10, End::Done));
        let times = fake.times.lock().unwrap();
        assert_eq!(times[4], Duration::ZERO);
        assert!(times[5] >= Duration::from_secs(2), "the sixth fetch waited for the grid");
    }

    #[test]
    fn what_is_stored_already_is_counted_while_the_grid_asks() {
        let clock = clock();
        let mut fake = Fake::new(clock);
        fake.stored = (0..50).map(|i| format!("p{i}")).collect();
        // The grid never stops asking: a pass over a filled store still ends, with no fetch.
        let out = fill_yielding(&fake, session(), &photos(50), Duration::ZERO, clock, 1000, &|| true, 1);
        assert_eq!((out.kept, out.end), (50, End::Done));
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_wait_for_the_grid_ends_with_the_session() {
        let clock = clock();
        let fake = Fake {
            session_ends_at: 10,
            ..Fake::new(clock)
        };
        let out = fill_yielding(&fake, session(), &photos(10), Duration::ZERO, clock, 1000, &|| true, 1);
        assert_eq!(out.end, End::SessionEnded);
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_pass_that_ended_done_or_at_the_cap_is_not_started_again_for_the_same_library() {
        for end in [End::Done, End::Cap] {
            let mut passes = Passes::default();
            assert!(passes.begin(session(), 7), "the first library read starts the fill");
            assert!(!passes.begin(session(), 7), "one worker at a time");
            passes.ended(session(), 7, Some(end), false);
            // The library is read again after every finished sync check.
            for _ in 0..3 {
                assert!(!passes.begin(session(), 7), "{end:?}: same session, same library: no new pass");
            }
        }
    }

    #[test]
    fn a_changed_library_or_another_session_starts_a_pass_again() {
        let mut passes = Passes::default();
        assert!(passes.begin(session(), 7));
        passes.ended(session(), 7, Some(End::Done), false);
        assert!(passes.begin(session(), 8), "a photo came, went or changed");
        passes.ended(session(), 8, Some(End::Done), false);
        assert!(!passes.begin(session(), 8));
        let next = SessionGeneration::for_test(2);
        assert!(passes.begin(next, 8), "another session has its own store");
    }

    #[test]
    fn a_pass_that_gave_up_ended_with_the_session_or_broke_starts_again() {
        for end in [Some(End::Gave), Some(End::SessionEnded), None] {
            let mut passes = Passes::default();
            assert!(passes.begin(session(), 7));
            passes.ended(session(), 7, end, false);
            assert!(passes.begin(session(), 7), "{end:?} left work to do");
        }
    }

    #[test]
    fn a_pass_with_transient_refusals_does_not_latch() {
        let mut passes = Passes::default();
        assert!(passes.begin(session(), 7));
        passes.ended(session(), 7, Some(End::Done), true);
        assert!(passes.begin(session(), 7), "the holes that failed are retried at the next read");
    }

    #[test]
    fn clearing_the_previews_or_a_new_cap_lets_the_fill_start_again() {
        let mut passes = Passes::default();
        assert!(passes.begin(session(), 7));
        passes.ended(session(), 7, Some(End::Cap), false);
        assert!(!passes.begin(session(), 7));
        passes.forget_finished();
        assert!(passes.begin(session(), 7), "reset: a pass runs again on a static library");
        // A pass that began before a reset does not latch what the reset cleared.
        passes.forget_finished();
        passes.ended(session(), 7, Some(End::Done), false);
        assert!(passes.begin(session(), 7));
    }

    #[test]
    fn a_finished_library_is_looked_at_again_after_a_while_for_the_servers_previews() {
        let mut passes = Passes::default();
        let t0 = Instant::now();
        assert!(passes.begin_at(session(), 7, t0));
        passes.ended_at(session(), 7, Some(End::Done), false, t0);
        assert!(!passes.begin_at(session(), 7, t0 + RECHECK_AFTER - Duration::from_secs(1)));
        assert!(passes.begin_at(session(), 7, t0 + RECHECK_AFTER), "has_preview may have changed");
    }

    #[test]
    fn the_library_mark_follows_ids_and_versions_and_nothing_else() {
        let rows = |version: i64| vec![("a", 1i64, 1i64, 10u64), ("b", 2, version, 20)];
        assert_eq!(library_mark(rows(1)), library_mark(rows(1)));
        assert_eq!(library_mark(rows(1)), library_mark(rows(1).into_iter().rev()), "order does not matter");
        assert_ne!(library_mark(rows(1)), library_mark(rows(2)), "a new version");
        assert_ne!(library_mark(rows(1)), library_mark(rows(1).into_iter().take(1)), "a photo left");
        assert_ne!(library_mark([("a", 1i64, 1i64, 10u64)]), library_mark([("c", 1i64, 1i64, 10u64)]));
    }

    #[test]
    fn the_back_off_ends_with_the_session() {
        let clock = clock();
        // The session is gone a few checks in, during the first 60 s wait.
        let fake = Fake {
            refuse_from: 0,
            refuse_with: ThumbRefused::RateLimited {
                retry_after: Duration::from_secs(60),
            },
            session_ends_at: 10,
            ..Fake::new(clock)
        };
        let out = fill_paced(&fake, session(), &photos(10), Duration::ZERO, clock, 1000);
        assert_eq!(out.end, End::SessionEnded);
        assert!(clock.now() < Duration::from_secs(60));
    }

    #[test]
    fn a_batch_that_the_server_refuses_with_429_waits_once() {
        let clock = clock();
        // The first three are fetched; the two batches after them are refused whole.
        let fake = Fake {
            refuse_from: 3,
            ..Fake::new(clock)
        };
        let out = fill_yielding(&fake, session(), &photos(9), Duration::ZERO, clock, 1000, &|| false, 3);
        assert_eq!((out.thumbnails, out.end), (3, End::Done));
        assert_eq!(out.refused.get("rate limited"), Some(&6));
        assert_eq!(clock.now(), RATE_WAIT * 2);
    }

    #[test]
    fn three_side_by_side_hold_to_the_same_budget() {
        let clock = clock();
        let fake = Fake::new(clock);
        let out = fill_yielding(&fake, session(), &photos(600), Duration::ZERO, clock, 60, &|| false, 3);
        assert_eq!((out.thumbnails, out.end), (600, End::Done));
        let times = fake.times.lock().unwrap();
        assert_eq!(times.iter().filter(|t| **t < WINDOW).count(), 60);
        // Any sliding minute holds at most 60.
        for (i, t) in times.iter().enumerate() {
            assert!(times.iter().skip(i).take_while(|u| **u - *t < WINDOW).count() <= 60);
        }
    }

    fn ids(n: usize) -> Vec<String> {
        photos(n).into_iter().map(|photo| photo.id).collect()
    }

    #[test]
    fn the_first_screen_asks_only_for_what_is_not_here_and_may_exist() {
        let clock = clock();
        let mut fake = Fake::new(clock);
        fake.stored = HashSet::from(["p1".to_owned()]);
        fake.absent = HashSet::from(["p3".to_owned()]);
        assert_eq!(first_screen(&fake, session(), &ids(5)), 3);
        assert_eq!(fake.calls.load(Ordering::SeqCst), 3);
        assert_eq!(fake.opened.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_first_screen_ends_at_the_first_ask_without_a_connection() {
        let clock = clock();
        let fake = Fake {
            refuse_from: 0,
            refuse_with: ThumbRefused::Offline,
            ..Fake::new(clock)
        };
        assert_eq!(first_screen(&fake, session(), &ids(5)), 0);
        assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    }
}
