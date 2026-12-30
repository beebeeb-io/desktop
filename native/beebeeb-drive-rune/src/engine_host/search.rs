//! Search on the real engine: [`EngineSearchSource`], in the running app (`shell::state::SEARCH_ON_ENGINE`, task
//! 2488). The local state is reached only through the engine's account-bound handle (`Engine::local_state`,
//! `Engine::local_state_for_changes`): a local state that is not the session's account's (a sign-out keeps the data)
//! is neither indexed nor searched, and Search says it is not available, never another account's names.
//!
//! What it answers, and from where:
//! - `search`: names in this computer's copy of the list, read by query from the index the engine keeps in `state.db`
//!   (`desktop_search::search_built`, no index in memory), any case, narrowed by kind, at most [`SHOWN`] results.
//!   Folders are not in the engine's index, so the Folders pill finds nothing yet; shared items are left out,
//!   also on a Mac where Finder has the folder "Shared with me". While nothing
//!   can be searched, it says why when the engine refused this PC's local state as not this account's
//!   (`Answer::NotThisAccounts`: the engine's own word, `LocalStateRefused::not_this_accounts`); any other refusal is
//!   `Unavailable`, but for a disk that is too full for the index: that is `NoRoom`, and Search says what helps.
//! - `details`: the facts of a result of the last query (kind, size, changed, where, on this PC or online only).
//! - `recent`, `remember`, `clear_recent` (DW-0801): the account's recent searches as the engine keeps them
//!   in its own local state (`Engine::recent_searches_for` and its neighbours: per account, through the same
//!   account-bound handle; deleted at sign-out and by Clear). Read when Search opens, changed on a worker, one piece
//!   of work at a time in the order asked; `recent` shows only what the engine answered, for the session of the
//!   moment. Nothing is kept anywhere else.
//!
//! Whose answer (review of desktop#378): a prepared index and a result belong to one SESSION, the engine's own turn
//! (`Engine::session_turn`: it moves on at every sign-in, unlock, lock and sign-out) together with the account. A
//! worker says the session it began in and ended in; the window takes an answer in only when that is the session
//! it sees now. An account's name alone is not enough: it stays the same across a lock.
//!
//! What is kept, and until when: the last query's results, the query asked, the recent searches and the work on its
//! way, each of ONE session. `opened`, `ask`, `remember`, `clear_recent` and `pump` first look whether that is still the
//! session of the moment and drop all of it when it is not (the window's side, no worker asked); `forget` drops it when
//! the window says so; and every reader hands out nothing of a session that is gone even before either ran. When Search
//! closes (`closed`), no result, no fact and no query is kept; the recent searches (at most ten) stay with the session,
//! and so does the word that the index was ready (a session and a number, no name).
//!
//! When it works (never from a draw): when Search opens (`opened`) the engine's index is brought up to date, behind the
//! index that is already there (a build that was refused for now is asked again every few seconds while Search is open;
//! only Try again is a person's press, and does not wait for the engine's pause after a build that failed); a query runs
//! when the window says the words or the pill changed (`ask`), when the index it waited for is ready, and again when the
//! refresh lands (`pump`). `wired`, `search` and `details` only read what is held.
//!
//! Thread rule: the index is brought up to date on a worker, and a query runs on a worker too, with a limit; the next
//! query cancels the one on its way. Its result answers only the query that asked (the words, the pill and the
//! preparation it ran on), and `search` says `Searching` until the first one for these words and pill lands. An earlier
//! result stays up until then, for at most [`STAYS_FOR`], so typing on shows no empty page per letter; a run again after a
//! refresh leaves it up until it lands. The window is woken when either lands.
//!
//! Must not: log a query, a recent search, a name or a path; keep a name or a search of a session that ended.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::{CredentialStores, Engine, LocalStateRefused};
use beebeeb_engine::desktop_search::{
    DesktopSearchResult, SearchIndexRefresh, Searched, is_database_busy, search_built, search_index_built,
};
use beebeeb_engine::drive_v2::model::{ROOT_NAME, mime_for_name};
use chrono::Local;

use super::log;
use super::trash::{kind_of, seconds_of, when};
use crate::frames::files::source::Details;
use crate::frames::search::source::{Answer, Hit, Loading, Narrow, Pumped, SearchSource};
use crate::ui::file_list::PcState;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_accounts;

/// An index made ready this recently is not made ready again when Search opens while it is still held.
pub const FRESH_FOR: Duration = Duration::from_secs(30);

/// A refused build (nothing synced yet, an unreadable list) is built again once it is this old, while Search is open.
pub const RETRY_AFTER: Duration = Duration::from_secs(3);

/// At most this many results are shown.
pub const SHOWN: usize = 100;

/// How long the result of the words before these stays up while these are answered.
pub const STAYS_FOR: Duration = Duration::from_millis(500);

/// Why there is no index to search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotReady {
    /// The engine refused this computer's local state, or cannot use it now.
    State(LocalStateRefused),
    /// The disk is too full to read every file into the index.
    NoRoom,
}

impl From<LocalStateRefused> for NotReady {
    fn from(refused: LocalStateRefused) -> Self {
        NotReady::State(refused)
    }
}

impl NotReady {
    /// This PC's local state is not provably this account's (the engine's own word).
    fn not_this_accounts(self) -> bool {
        matches!(self, NotReady::State(refused) if refused.not_this_accounts())
    }

    /// The log's line.
    // words for the log
    fn words(self) -> &'static str {
        match self {
            NotReady::State(_) => "search: the list on this PC could not be read",
            NotReady::NoRoom => "search: the disk is too full for the index",
        }
    }
}

/// What Search needs of the engine: whose session it is, the local index (disk work: a worker calls it), and a way
/// to wake the window. The running app's is the engine handle; a test's reads a state database of its own.
pub trait SearchHost: Send + Sync + 'static {
    /// The engine's session turn: it moves on at every sign-in, unlock, lock and sign-out.
    type Turn: Copy + Eq + Send + 'static;
    /// The signed-in account (in memory, never waits); `None`: signed out.
    fn account(&self) -> Option<String>;
    /// The session's turn now. In memory, never waits.
    fn turn(&self) -> Self::Turn;
    /// A session is in memory (signed in and unlocked). Never waits.
    fn unlocked(&self) -> bool;
    /// The index is there and whole now, so it can be asked before `prepare` is done (disk work, nothing written,
    /// never waits for a writer).
    fn standing(&self) -> bool {
        false
    }
    /// WRITES (disk work): bring the index of this computer's local state up to date. `Err`: why there is nothing to
    /// search, as the engine's account-bound handle says it (another account's local state, nothing synced yet, …); a
    /// list that cannot be read is `Unreadable`, a disk that is too full `NoRoom`. `pressed`: a person asked for it (Try
    /// again), so a build that just failed is begun again at once.
    fn prepare(&self, pressed: bool) -> Result<(), NotReady>;
    /// The `limit` best files for `query` in that index, shared items left out (disk work, nothing written); `None`
    /// when `cancelled` said so. `Err` as for `prepare`; `NothingSynced` while the index is not whole.
    fn query(
        &self,
        query: &str,
        limit: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<DesktopSearchResult>>, LocalStateRefused>;
    /// Which of these files are kept on this computer (disk work: a query's worker calls it). Empty when it cannot be
    /// read: their place is then said as the index has it.
    fn kept(&self, _ids: &[String]) -> HashSet<String> {
        HashSet::new()
    }
    /// How far the first listing of the files has come while a first sign-in still gets them (DW-0802b): `None`
    /// when it is not known or the list is whole. In memory, never waits.
    fn listing(&self) -> Option<Loading> {
        None
    }
    /// The recent searches of the account of the session `turn`, newest first (disk work: a worker calls it). `Err`:
    /// none can be read (another account's local state, nothing synced yet, the session moved on).
    fn recent_searches(&self, turn: Self::Turn) -> Result<Vec<String>, ()>;
    /// WRITES (disk work): `query` is the newest recent search of the account of the session `turn`. Answers the list
    /// as it is now kept; `Err`: nothing was kept.
    fn remember_search(&self, turn: Self::Turn, query: &str) -> Result<Vec<String>, ()>;
    /// WRITES (disk work, Clear): the recent searches of the account of the session `turn` are deleted. `Err`: they
    /// were not.
    fn clear_recent_searches(&self, turn: Self::Turn) -> Result<(), ()>;
    /// How the account shares its items, by item id ("Anyone with the link"): a network read, so a worker calls it.
    /// Empty when it cannot be read: the details then have no Shared row.
    fn shared_words(&self) -> std::collections::HashMap<String, String> {
        std::collections::HashMap::new()
    }
    fn wake(&self);
}

impl<C: CredentialStores> SearchHost for Engine<C> {
    type Turn = SessionGeneration;

    fn account(&self) -> Option<String> {
        self.account_email().or_else(|| self.user_id())
    }

    fn turn(&self) -> SessionGeneration {
        self.session_turn()
    }

    fn unlocked(&self) -> bool {
        self.has_session()
    }

    fn standing(&self) -> bool {
        self.local_state_for_search()
            .and_then(|state| state.with(search_index_built))
            == Ok(true)
    }

    fn prepare(&self, pressed: bool) -> Result<(), NotReady> {
        // Task 2488: the signed-in account's local state only; any refusal touches nothing, and keeps its kind.
        let written = self
            .local_state_for_search_index()
            .and_then(|state| state.refresh_search_index_unless_busy(pressed));
        if matches!(written, Ok(Ok(SearchIndexRefresh::Done))) {
            return Ok(());
        }
        // Not brought up to date (the database is busy, a full disk): what is there is searched, if whole.
        if self.local_state_for_search()?.with(search_index_built)? {
            return Ok(());
        }
        Err(match written {
            Ok(Ok(SearchIndexRefresh::NoRoom)) => NotReady::NoRoom,
            // Busy, or the engine is walking the files: getting ready, and asked again shortly.
            Ok(Ok(_)) => LocalStateRefused::NothingSynced.into(),
            Ok(Err(_)) => LocalStateRefused::Unreadable.into(),
            Err(refused) => refused.into(),
        })
    }

    fn query(
        &self,
        query: &str,
        limit: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<DesktopSearchResult>>, LocalStateRefused> {
        let state = self.local_state_for_search()?;
        let searched = state.with(|db| search_built(db, query, limit, true, cancelled))?;
        let searched = searched.map_err(|error| {
            if is_database_busy(&error) {
                LocalStateRefused::NothingSynced
            } else {
                LocalStateRefused::Unreadable
            }
        });
        match searched? {
            Searched::Found(results) => Ok(Some(results)),
            Searched::NotBuilt => Err(LocalStateRefused::NothingSynced),
            Searched::Cancelled => Ok(None),
        }
    }

    fn kept(&self, ids: &[String]) -> HashSet<String> {
        let read = self
            .local_state_for_search()
            .and_then(|state| state.with(|db| db.sizes_and_kept(ids)));
        match read {
            Ok(Ok(of)) => of.into_iter().filter(|(_, (_, kept))| *kept).map(|(id, _)| id).collect(),
            _ => HashSet::new(),
        }
    }

    fn listing(&self) -> Option<Loading> {
        let (listed, total) = self.first_listing()?;
        Some(Loading { listed, total })
    }

    fn recent_searches(&self, turn: SessionGeneration) -> Result<Vec<String>, ()> {
        self.recent_searches_for(turn).map_err(|_| ())
    }

    fn remember_search(&self, turn: SessionGeneration, query: &str) -> Result<Vec<String>, ()> {
        self.remember_search_for(turn, query).map_err(|_| ())
    }

    fn clear_recent_searches(&self, turn: SessionGeneration) -> Result<(), ()> {
        self.clear_recent_searches_for(turn).map_err(|_| ())
    }

    fn shared_words(&self) -> HashMap<String, String> {
        let Ok(overview) = self.shares_overview() else {
            return HashMap::new();
        };
        let mut words = HashMap::new();
        for share in &overview.by_me {
            let people = share.members.len();
            let line = if people == 1 {
                "1 person".to_string()
            } else {
                format!("{people} people")
            };
            words.insert(share.item_id.clone(), line);
        }
        // A link past its end opens for nobody (no date: one of the item's links never ends).
        let ended = |at: &str| seconds_of(at).is_some_and(|at| at <= Local::now().timestamp());
        for link in overview.links.iter().filter(|link| !link.expires_at.as_deref().is_some_and(ended)) {
            words.insert(link.item_id.clone(), "Anyone with the link".to_string());
        }
        words
    }

    fn wake(&self) {
        self.wake_host();
    }
}

/// One session: the engine's turn and the account signed in with the vault open.
#[derive(Clone, PartialEq, Eq)]
struct Session<T> {
    turn: T,
    account: String,
}

/// The session `host` is in now; `None`: no one is signed in with the vault open.
fn session_of<H: SearchHost>(host: &H) -> Option<Session<H::Turn>> {
    if !host.unlocked() {
        return None;
    }
    let account = host.account()?;
    Some(Session {
        turn: host.turn(),
        account,
    })
}

/// A query as it was asked: the words, the pill, and the preparation it ran on (by number). A result answers only the
/// query that asked for it, on that preparation.
type Asked = (String, Narrow, u64);

/// The index is ready to be asked: the session it was made ready in and its number among those.
struct Held<T> {
    of: Session<T>,
    number: u64,
}

/// A worker's answer, with the number of the job that asked.
enum Landed<T> {
    /// The index that is there can be asked while the job brings it up to date; the session that was seen in.
    Standing(u64, Session<T>),
    /// The index is ready or why not, and the session that was done in (`None`: the session was not the same after
    /// the work as before).
    Built(u64, Option<Session<T>>, Result<(), NotReady>),
    /// How the account shares its items, read after a build, and the session it was read in (`None`: the session
    /// was not the same after the read as before).
    Shared(Option<Session<T>>, HashMap<String, String>),
    /// A query's results (each with its facts) or why there are none, and the session it ran in.
    Found(
        u64,
        Session<T>,
        Asked,
        Result<Vec<(Hit, DesktopSearchResult)>, LocalStateRefused>,
    ),
    /// The recent searches as the engine keeps them after a read or a change, and the session the work ran in
    /// (`None`: the session was not the same after the work as before).
    Recent(u64, Option<Session<T>>, Result<Vec<String>, ()>),
}

/// A piece of work on the recent searches, in the order the window asked for it.
enum RecentWork {
    /// Read them (Search opened).
    Read,
    /// Keep a search the person ran as the newest.
    Remember(String),
    /// Delete them (Clear).
    Clear,
}

/// Search on the real engine. See the module's doc.
pub struct EngineSearchSource<H: SearchHost> {
    host: Arc<H>,
    answers: mpsc::Sender<Landed<H::Turn>>,
    inbox: mpsc::Receiver<Landed<H::Turn>>,
    /// The session everything below belongs to (`None`: no one signed in with the vault open, and nothing held).
    of: Option<Session<H::Turn>>,
    held: Option<Held<H::Turn>>,
    /// Numbers the preparations taken in.
    installed: u64,
    /// Numbers the jobs sent: an answer counts only for the job that is still waited for.
    jobs: u64,
    /// When the last build was answered (a failure too).
    built_at: Option<Instant>,
    /// How old a refusal is before it is built again.
    retry_after: Duration,
    /// Search was opened in this session: only then does a refusal come back for another build.
    watching: bool,
    /// The build on its way.
    building: Option<u64>,
    /// A person's press on Try again waits for its answer, and whether the build on its way is the one for it (a press
    /// during a build that was asked by itself gets the next).
    pressed: Option<bool>,
    /// Why the last build of a session built nothing, and that session (`None`: it built, or none was refused). Said
    /// only to that session (`not_this_accounts`).
    refused: Option<(Session<H::Turn>, NotReady)>,
    /// The refusal the log has: a refusal comes back every few seconds, and is said once.
    said: Option<NotReady>,
    /// What the window asked for last: run again when a new index lands.
    wanted: Option<(String, Narrow)>,
    /// The query on its way.
    asked: Option<(u64, Asked)>,
    /// Tells the worker of that query to stop.
    cancel: Arc<AtomicBool>,
    /// Since when an answer is waited for that is not here yet, through every query typed over meanwhile, and whether the
    /// window was told that the earlier result no longer stands ([`STAYS_FOR`]).
    waits: Option<(Instant, bool)>,
    /// The last result, and the query it answers.
    found: Option<(Asked, Arc<[Hit]>)>,
    /// What the engine said of each file of that result: what `details` answers from.
    facts: Vec<DesktopSearchResult>,
    /// How the account shares its items (item id to words), and the session it was read in. Read after a build.
    shared: Option<SharedTurn<H::Turn>>,
    /// A read of the shares is on its way.
    shared_out: bool,
    /// The recent searches as the engine last answered them, newest first, and the session that work ran in.
    recent: Option<(Session<H::Turn>, Vec<String>)>,
    /// The work on the recent searches that is on its way (one at a time), by job number.
    recent_out: Option<u64>,
    /// The work on the recent searches that waits for the one on its way, in the order asked.
    recent_next: VecDeque<RecentWork>,
}

#[cfg(test)]
thread_local! {
    /// How many Search adapters this thread made (a test proves the shell made none).
    static MADE_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many Search adapters this thread made.
#[cfg(test)]
pub(crate) fn made_here() -> usize {
    MADE_HERE.with(std::cell::Cell::get)
}

impl<H: SearchHost> EngineSearchSource<H> {
    /// Nothing is read until Search opens.
    pub fn new(host: Arc<H>) -> Self {
        #[cfg(test)]
        MADE_HERE.with(|made| made.set(made.get() + 1));
        let (answers, inbox) = mpsc::channel();
        Self {
            host,
            answers,
            inbox,
            of: None,
            held: None,
            installed: 0,
            jobs: 0,
            built_at: None,
            retry_after: RETRY_AFTER,
            watching: false,
            building: None,
            pressed: None,
            refused: None,
            said: None,
            wanted: None,
            asked: None,
            cancel: Arc::default(),
            waits: None,
            found: None,
            facts: Vec::new(),
            shared: None,
            shared_out: false,
            recent: None,
            recent_out: None,
            recent_next: VecDeque::new(),
        }
    }

    /// The index, while the session it was built in is the current one. Asked on every reader: an index of a
    /// session that ended is never handed out, even before the next `pump` drops it.
    fn current(&self) -> Option<&Held<H::Turn>> {
        let now = session_of(&*self.host)?;
        self.held.as_ref().filter(|held| held.of == now)
    }

    /// The current session's last build was refused because this PC's local state is not provably this account's
    /// (the engine's `not_this_accounts`). Asked on every reader, as `current`: a refusal of a session that ended is
    /// never said, even before the next `pump` drops it.
    fn not_this_accounts(&self) -> bool {
        let Some(now) = session_of(&*self.host) else {
            return false;
        };
        self.refused
            .as_ref()
            .is_some_and(|(of, refused)| *of == now && refused.not_this_accounts())
    }

    /// The current session's last build was refused for a reason that passes (not this account's state: that stays
    /// said, and is never built again by itself).
    fn refused_for_now(&self) -> bool {
        let Some(now) = session_of(&*self.host) else {
            return false;
        };
        self.refused
            .as_ref()
            .is_some_and(|(of, refused)| *of == now && !refused.not_this_accounts())
    }

    /// Nothing is held and the first sync has not given this PC a list yet (`NothingSynced`): the files are being got
    /// ready, which is not "not available".
    fn getting_ready(&self) -> bool {
        let Some(now) = session_of(&*self.host) else {
            return false;
        };
        self.current().is_none()
            && self
                .refused
                .as_ref()
                .is_some_and(|(of, refused)| *of == now && *refused == LocalStateRefused::NothingSynced.into())
    }

    /// Nothing is held and the disk is too full for the index. Said until a build is done, also while one is asked again
    /// by itself (the words would flicker every few seconds), but not while a person's press waits for its answer.
    fn no_room(&self) -> bool {
        let Some(now) = session_of(&*self.host) else {
            return false;
        };
        self.current().is_none()
            && self.pressed.is_none()
            && self
                .refused
                .as_ref()
                .is_some_and(|(of, refused)| *of == now && *refused == NotReady::NoRoom)
    }

    /// `refused` is why nothing can be searched; the log says it once.
    fn refuse(&mut self, of: Session<H::Turn>, refused: NotReady) {
        self.refused = Some((of, refused));
        if self.said.replace(refused) != Some(refused) {
            log(refused.words());
        }
    }

    /// How far the first listing is, only while it is not whole.
    fn listing_now(&self) -> Option<Loading> {
        self.host.listing().filter(|l| l.listed < l.total)
    }

    /// Follow the session of the moment: when it is not the one this source's state belongs to, all of that state
    /// goes now. `true`: something a draw reads went.
    fn follow(&mut self) -> bool {
        let now = session_of(&*self.host);
        if self.of == now {
            return false;
        }
        let held = self.held.is_some()
            || self.found.is_some()
            || self.refused.is_some()
            || self.building.is_some()
            || self.asked.is_some()
            || self.recent.is_some()
            || self.recent_out.is_some();
        self.forget();
        self.of = now;
        held
    }

    /// A build for the session of the moment is on its way.
    fn building_now(&self) -> bool {
        self.building.is_some() && self.of.is_some() && self.of == session_of(&*self.host)
    }

    /// The query on its way is not wanted any more: its worker stops, and its answer is nobody's.
    fn cancel_query(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        self.asked = None;
    }

    /// The last result and its facts go.
    fn drop_found(&mut self) {
        self.found = None;
        self.facts = Vec::new();
        self.waits = None;
    }

    /// The result of other words still stands: the answer to these is not waited for long yet.
    fn earlier_stands(&self) -> bool {
        self.waits.is_none_or(|(since, _)| since.elapsed() < STAYS_FOR)
    }

    /// Bring the index up to date on a worker, for the session of the moment. `pressed`: a person asked for it.
    fn build(&mut self, pressed: bool) {
        if self.building.is_some() || self.of.is_none() {
            return;
        }
        self.jobs += 1;
        let (host, answers, job) = (self.host.clone(), self.answers.clone(), self.jobs);
        let started = std::thread::Builder::new().name("search-index".into()).spawn(move || {
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let before = session_of(&*host);
                if let Some(standing) = before.clone()
                    && host.standing()
                    && session_of(&*host).as_ref() == Some(&standing)
                {
                    let _ = answers.send(Landed::Standing(job, standing));
                    host.wake();
                }
                let ready = host.prepare(pressed);
                // The same session after the work as before it, or the answer is nobody's.
                (
                    before.filter(|before| session_of(&*host).as_ref() == Some(before)),
                    ready,
                )
            }));
            let (of, ready) = built.unwrap_or((None, Err(LocalStateRefused::Unreadable.into())));
            let built = of.is_some() && ready.is_ok();
            let _ = answers.send(Landed::Built(job, of, ready));
            host.wake();
            if built {
                // The shares are a call to the server: after the index is in, never before it.
                let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let before = session_of(&*host);
                    let words = host.shared_words();
                    (
                        before.filter(|before| session_of(&*host).as_ref() == Some(before)),
                        words,
                    )
                }));
                let (of, words) = read.unwrap_or((None, HashMap::new()));
                let _ = answers.send(Landed::Shared(of, words));
                host.wake();
            }
        });
        if started.is_ok() {
            self.building = Some(job);
            if pressed {
                self.pressed = Some(true);
            }
        } else {
            self.pressed = None;
            log("search: could not start a thread for the index");
            self.built_at = Some(Instant::now());
        }
    }

    /// Run what the window asked for on a worker, on the current session's index: at most [`SHOWN`] results of the
    /// pill's kind, sent back with the query they answer. Nothing while no index of this session is ready, or the
    /// answer to this very query is here or on its way. Any other query on its way is cancelled.
    fn run_wanted(&mut self) {
        let Some((query, narrow)) = self.wanted.clone() else {
            return;
        };
        let Some(held) = self.current() else {
            return;
        };
        let asked: Asked = (query, narrow, held.number);
        let here = self.found.as_ref().is_some_and(|(of, _)| *of == asked);
        if here {
            self.cancel_query();
            self.waits = None;
            return;
        }
        if self.asked.as_ref().is_some_and(|(_, of)| *of == asked) {
            return;
        }
        let of = held.of.clone();
        self.cancel_query();
        self.cancel = Arc::default();
        self.waits.get_or_insert_with(|| (Instant::now(), false));
        self.jobs += 1;
        let (host, answers, job, sent) = (self.host.clone(), self.answers.clone(), self.jobs, asked.clone());
        let cancel = self.cancel.clone();
        let started = std::thread::Builder::new().name("search-query".into()).spawn(move || {
            let (query, narrow, _) = &sent;
            // A pill narrows after the engine's limit: ask for more, keep SHOWN.
            let limit = if *narrow == Narrow::All { SHOWN } else { SHOWN * 10 };
            let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let found = host.query(query, limit, &|| cancel.load(Ordering::SeqCst))?;
                Ok(found.map(|results| {
                    let mut shown = results
                        .into_iter()
                        .map(|result| (hit_of(&result), result))
                        .filter(|(hit, _)| narrow.keeps(hit.kind))
                        .take(SHOWN)
                        .collect::<Vec<_>>();
                    let ids: Vec<String> = shown.iter().map(|(hit, _)| hit.id.clone()).collect();
                    let kept = host.kept(&ids);
                    for (hit, result) in shown.iter_mut().filter(|(hit, _)| kept.contains(&hit.id)) {
                        hit.pc = pc_of(&result.status, true);
                    }
                    shown
                }))
            }))
            .unwrap_or(Err(LocalStateRefused::Unreadable));
            // Cancelled: the next query answers, and no name is left on its way to a window that closed.
            if let Some(found) = found.transpose().filter(|_| !cancel.load(Ordering::SeqCst)) {
                let _ = answers.send(Landed::Found(job, of, sent, found));
                host.wake();
            }
        });
        if started.is_ok() {
            self.asked = Some((job, asked));
        } else {
            log("search: could not start a thread for a query");
        }
    }

    /// Queue `work` on the recent searches for the session of the moment (none signed in with the vault open:
    /// nothing is queued), and start it when nothing else on them is on its way.
    fn ask_recent(&mut self, work: RecentWork) {
        self.follow();
        if self.of.is_none() {
            return;
        }
        if matches!(work, RecentWork::Clear) {
            // What waits would be deleted by this Clear anyway: it goes now.
            self.recent_next.clear();
        }
        self.recent_next.push_back(work);
        self.start_recent();
    }

    /// The next work on the recent searches, on a worker, for the session this source's state belongs to: the
    /// worker asks the engine only while that is still the session, under that session's turn, and its answer counts
    /// only when the session after the work is the same as before. One at a time, in the order asked.
    fn start_recent(&mut self) {
        if self.recent_out.is_some() {
            return;
        }
        let Some(of) = self.of.clone() else {
            self.recent_next.clear();
            return;
        };
        let Some(work) = self.recent_next.pop_front() else {
            return;
        };
        self.jobs += 1;
        let (host, answers, job) = (self.host.clone(), self.answers.clone(), self.jobs);
        let started = std::thread::Builder::new().name("search-recent".into()).spawn(move || {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Some(before) = session_of(&*host).filter(|now| *now == of) else {
                    return (None, Err(()));
                };
                let list = match &work {
                    RecentWork::Read => host.recent_searches(before.turn),
                    RecentWork::Remember(query) => host.remember_search(before.turn, query),
                    RecentWork::Clear => host.clear_recent_searches(before.turn).map(|()| Vec::new()),
                };
                // The same session after the work as before it, or the answer is nobody's.
                let same = session_of(&*host).as_ref() == Some(&before);
                (same.then_some(before), list)
            }));
            let (of, list) = done.unwrap_or((None, Err(())));
            let _ = answers.send(Landed::Recent(job, of, list));
            host.wake();
        });
        if started.is_ok() {
            self.recent_out = Some(job);
        } else {
            log("search: could not start a thread for the recent searches");
            self.recent_next.clear();
        }
    }

    fn take_in(&mut self, landed: Landed<H::Turn>) {
        match landed {
            Landed::Standing(job, of) => {
                let waited = self.building == Some(job) && Some(&of) == self.of.as_ref();
                if waited && self.current().is_none() {
                    self.installed += 1;
                    self.held = Some(Held {
                        of,
                        number: self.installed,
                    });
                    self.refused = None;
                    self.run_wanted();
                }
            }
            Landed::Built(job, of, result) => {
                if self.building != Some(job) {
                    // A build asked before a forget: nobody waits for it.
                    return;
                }
                self.building = None;
                let press_waits = self.pressed.take() == Some(false);
                if of.is_none() || of != self.of {
                    // Built for a session that is gone, or across a change of session: dropped, never held. The
                    // session of the moment builds its own when Search opens.
                    self.built_at = None;
                    return;
                }
                if result.is_ok() {
                    // The shares are read after it, whether Search is still open or not.
                    self.shared_out = true;
                }
                if !self.watching {
                    // Search closed meanwhile: nothing is held for it.
                    return;
                }
                self.built_at = Some(Instant::now());
                match (of, result) {
                    (Some(of), Ok(())) => {
                        self.installed += 1;
                        self.held = Some(Held {
                            of,
                            number: self.installed,
                        });
                        self.refused = None;
                        self.said = None;
                        // The query runs again on what the refresh left; what is shown stays until it lands.
                        self.cancel_query();
                        self.run_wanted();
                    }
                    // Kept: the index ready before still answers its own session. None before: not wired, and why is
                    // kept for `search` to say (only to this session).
                    (Some(of), Err(refused)) => {
                        self.refuse(of, refused);
                        if press_waits {
                            self.build(true);
                        }
                    }
                    // Not reached: a build of no session returned above.
                    (None, _) => {}
                }
            }
            Landed::Shared(of, words) => {
                self.shared_out = false;
                if let Some(of) = of.filter(|of| self.watching && Some(of) == self.of.as_ref()) {
                    self.shared = Some((of, words));
                }
            }
            Landed::Found(job, of, asked, found) => {
                if self.asked.as_ref().map(|(waited, _)| *waited) != Some(job) {
                    return;
                }
                self.asked = None;
                let mine = Some(&of) == self.of.as_ref() && self.current().is_some_and(|held| held.number == asked.2);
                if !mine {
                    return;
                }
                match found {
                    Ok(found) => {
                        let (hits, facts): (Vec<_>, Vec<_>) = found.into_iter().unzip();
                        self.found = Some((asked, hits.into()));
                        self.facts = facts;
                        self.waits = None;
                    }
                    // As a refused preparation: nothing is searchable until the next one.
                    Err(refused) => {
                        self.held = None;
                        self.drop_found();
                        self.built_at = Some(Instant::now());
                        self.refuse(of, refused.into());
                    }
                }
            }
            Landed::Recent(job, of, list) => {
                if self.recent_out != Some(job) {
                    // Asked before a forget: nobody waits for it.
                    return;
                }
                self.recent_out = None;
                match (of, list) {
                    // Only what the engine answered, for the session this source's state belongs to.
                    (Some(of), Ok(list)) if Some(&of) == self.of.as_ref() => self.recent = Some((of, list)),
                    // Not read or not kept: what is held still says what the engine keeps (a change that failed
                    // changed nothing there). Across a change of session: nobody's.
                    (Some(of), Err(())) if Some(&of) == self.of.as_ref() => {
                        log("search: the recent searches could not be read or kept")
                    }
                    _ => {}
                }
                self.start_recent();
            }
        }
    }
}

impl<H: SearchHost> SearchSource for EngineSearchSource<H> {
    /// An index of the current session is held, or is being built (a query then reads `Searching`). Reads only.
    fn wired(&self) -> bool {
        self.current().is_some() || (self.building_now() && !self.no_room()) || self.getting_ready()
    }

    /// The recent searches the engine answered for the session of the moment, newest first; none while it has not
    /// (yet) answered, or for another session. Reads only: never asks the engine (a draw calls it).
    fn recent(&self) -> Vec<String> {
        let Some(now) = session_of(&*self.host) else {
            return Vec::new();
        };
        match &self.recent {
            Some((of, list)) if *of == now => list.clone(),
            _ => Vec::new(),
        }
    }

    /// Clear: the engine deletes the account's recent searches (on a worker); the list goes when it answered.
    fn clear_recent(&mut self) {
        self.ask_recent(RecentWork::Clear);
    }

    /// A search the person ran: the engine keeps it as the newest (on a worker); the list shows it when it answered.
    fn remember(&mut self, query: &str) {
        let query = query.trim();
        if query.is_empty() {
            return;
        }
        self.ask_recent(RecentWork::Remember(query.to_string()));
    }

    /// Search opened: the recent searches are read when none of this session are held; the index is built when none
    /// of this session is held, or what is held is old.
    fn opened(&mut self) {
        self.follow();
        let recent_held = self.recent.as_ref().is_some_and(|(of, _)| Some(of) == self.of.as_ref());
        if !recent_held && self.recent_out.is_none() && self.recent_next.is_empty() {
            self.ask_recent(RecentWork::Read);
        }
        self.watching = self.of.is_some();
        // A refusal is never "fresh": opening Search builds again.
        let fresh = self.built_at.is_some_and(|at| at.elapsed() < FRESH_FOR) && !self.refused_for_now();
        if !fresh {
            self.build(false);
        }
    }

    /// Search closed: the retry of a refused build stops (it would rebuild, with the engine's lock, behind a window
    /// that shows no search), the query on its way is cancelled, and no result is kept, nor one that has landed and
    /// was not taken in. That the index was ready stays (no name in it): the next opening asks it at once. A
    /// preparation on its way finishes (its work is in `state.db`).
    fn closed(&mut self) {
        self.watching = false;
        self.built_at = None;
        self.wanted = None;
        self.shared = None;
        self.drop_found();
        self.cancel_query();
        while let Ok(landed) = self.inbox.try_recv() {
            self.take_in(landed);
        }
    }

    /// Try again: build the index now, for the session of the moment. A build on its way is kept: it answers, or the one
    /// for this press comes right after it.
    fn rebuild(&mut self) {
        self.follow();
        self.watching = self.of.is_some();
        if self.building.is_some() {
            self.pressed.get_or_insert(false);
        } else {
            self.build(true);
        }
    }

    /// The words or the pill changed: the query runs on a worker (now, or when the index lands).
    fn ask(&mut self, query: &str, narrow: Narrow) {
        self.follow();
        let query = query.trim();
        if query.is_empty() {
            self.wanted = None;
            self.cancel_query();
            // The recent searches show now: the next words begin without a result.
            self.drop_found();
            return;
        }
        self.wanted = Some((query.to_string(), narrow));
        self.run_wanted();
    }

    /// The session moved on: everything held goes now, on the window's side. Then what the workers sent, each only
    /// for the session the window sees.
    fn pump(&mut self) -> Pumped {
        let mut changed = self.follow();
        while let Ok(landed) = self.inbox.try_recv() {
            self.take_in(landed);
            changed = true;
        }
        if let Some((since, told)) = &mut self.waits
            && !*told
            && since.elapsed() >= STAYS_FOR
        {
            *told = true;
            changed = true;
        }
        // A refusal that passes (the first sync, a list that could not be read) is built again after a short wait.
        let waiting = self.watching && self.building.is_none() && self.current().is_none() && self.refused_for_now();
        if waiting && self.built_at.is_none_or(|at| at.elapsed() >= self.retry_after) {
            self.build(false);
        }
        Pumped {
            changed,
            busy: self.building.is_some()
                || self.shared_out
                || self.asked.is_some()
                || self.recent_out.is_some()
                || waiting,
        }
    }

    /// Every name and every search goes: the index, the last result, what was asked, the recent searches and the
    /// work on them that waits. A worker still out answers nobody.
    fn forget(&mut self) {
        self.held = None;
        self.drop_found();
        self.cancel_query();
        self.shared = None;
        self.wanted = None;
        self.building = None;
        self.built_at = None;
        self.watching = false;
        self.pressed = None;
        self.refused = None;
        self.said = None;
        self.recent = None;
        self.recent_out = None;
        self.recent_next.clear();
    }

    /// The result of THIS query on the current session's index, else `Searching` while it runs. With no index of this
    /// session: `NotThisAccounts` when its build was refused as another account's local state, `NoRoom` when the disk is
    /// too full for it, else `Unavailable`.
    /// Reads only: the query is started by `ask`, never here.
    fn search(&self, query: &str, narrow: Narrow) -> Answer {
        if self.current().is_none() {
            // The first index of this session is being built: the query is answered when it lands.
            return if self.getting_ready() && self.listing_now().is_some() {
                // The first sign-in still lists the files: no match yet, and the note says how far it is.
                Answer::Found {
                    hits: Arc::from([]),
                    loading: self.listing_now(),
                }
            } else if self.no_room() {
                Answer::NoRoom
            } else if self.building_now() || self.getting_ready() {
                Answer::Searching
            } else if self.not_this_accounts() {
                // This PC's local state is another account's: Search says why; nothing of it was read.
                Answer::NotThisAccounts
            } else {
                Answer::Unavailable
            };
        }
        let query = query.trim();
        if query.is_empty() {
            return Answer::Found {
                hits: Arc::from([]),
                loading: None,
            };
        }
        match &self.found {
            // Of this session (checked above); of an earlier preparation only while the query runs again.
            Some(((words, pill, _), hits)) if words == query && *pill == narrow => Answer::Found {
                hits: Arc::clone(hits),
                loading: self.listing_now(),
            },
            // Of the words before these, for a moment. Never an earlier "no results": that says something of these.
            Some((_, hits)) if !hits.is_empty() && self.earlier_stands() => Answer::Found {
                hits: Arc::clone(hits),
                loading: self.listing_now(),
            },
            _ => Answer::Searching,
        }
    }

    fn size_and_time(&self, id: &str) -> Option<(i64, i64)> {
        let record = self.facts.iter().find(|record| record.file_id == id)?;
        Some((record.size_bytes, record.modified_at))
    }

    fn details(&self, id: &str) -> Option<Details> {
        self.current()?;
        let record = self.facts.iter().find(|record| record.file_id == id)?;
        let (_, hits) = self.found.as_ref()?;
        let pc = hits.iter().find(|hit| hit.id == id).and_then(|hit| hit.pc);
        let now = session_of(&*self.host)?;
        let shared = self
            .shared
            .as_ref()
            .filter(|(of, _)| *of == now)
            .and_then(|(_, words)| words.get(id))
            .cloned()
            .unwrap_or_default();
        let mut details = details_of(record, pc);
        details.shared = shared;
        Some(details)
    }
}

/// The PC column of a record: online only, or on this PC, and whether it is kept there, as in Files
/// (`drive_v2::model::local_state`). Anything else (syncing, an error): not said.
fn pc_of(status: &str, kept: bool) -> Option<PcState> {
    match status {
        "cloud_only" if kept && cfg!(target_os = "macos") => Some(PcState::Keeping),
        "cloud_only" => Some(PcState::OnlineOnly),
        "local" if kept => Some(PcState::AvailableOffline),
        "local" => Some(PcState::Downloaded),
        _ => None,
    }
}

/// Where a record is: its folders, "Documents › Legal"; "Files" at the top.
fn place_of(rel_path: &str) -> String {
    let parts: Vec<&str> = rel_path.split(['/', '\\']).filter(|part| !part.is_empty()).collect();
    match parts.split_last() {
        Some((_, folders)) if !folders.is_empty() => folders.join(" \u{203A} "),
        _ => ROOT_NAME.to_string(),
    }
}

fn hit_of(record: &DesktopSearchResult) -> Hit {
    Hit {
        id: record.file_id.clone(),
        name: record.name.clone(),
        kind: kind_of(false, mime_for_name(&record.name)),
        changed: when(record.modified_at, Local::now()),
        size: crate::source::format_size(record.size_bytes.max(0)),
        place: place_of(&record.rel_path),
        pc: pc_of(&record.status, false),
    }
}

/// The details panel's facts: only what the engine's result says, and `pc`, its row's place. Who it is shared with, its
/// versions and the device that changed it are not known here, and stay empty.
fn details_of(record: &DesktopSearchResult, pc: Option<PcState>) -> Details {
    let mime = mime_for_name(&record.name);
    let size = crate::source::format_size(record.size_bytes.max(0));
    // The words of Files' own card (`files::row_facts`).
    let offline_note = match pc {
        Some(PcState::OnlineOnly) => format!("Online only now \u{00B7} {size}"),
        Some(PcState::Downloaded) => format!("Downloaded \u{00B7} {size}"),
        Some(PcState::AvailableOffline) => format!("Kept on {} \u{00B7} {size}", beebeeb_engine::device_word!()),
        Some(PcState::Keeping) => format!("Not on {} yet \u{00B7} {size}", beebeeb_engine::device_word!()),
        None => size.clone(),
    };
    let item = crate::source::DriveItem {
        id: record.file_id.clone(),
        parent_id: None,
        name: record.name.clone(),
        is_folder: false,
        size: Some(record.size_bytes),
        child_count: None,
        modified_at: String::new(),
        mime: mime.map(str::to_string),
        has_thumbnail: false,
        shared_type: None,
        shared_badges: Vec::new(),
        pc_status: None,
        is_protected: false,
    };
    Details {
        kind: crate::frames::files::source::kind_of(&item).to_string(),
        size,
        changed: when(record.modified_at, Local::now()),
        changed_on: None,
        added: None,
        where_: place_of(&record.rel_path),
        versions: None,
        shared: String::new(),
        offline_note,
        kept_offline: matches!(pc, Some(PcState::AvailableOffline | PcState::Keeping)),
        // No picture of the file is read here: the page preview, never a sample picture.
        picture: false,
    }
}

/// A turn's session with the map it shares.
type SharedTurn<T> = (Session<T>, HashMap<String, String>);
