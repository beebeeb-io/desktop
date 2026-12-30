//! "Continue as": somebody who is signed in to another Beebeeb app on this Mac signs in here with one tap, and this app
//! leaves its own account for the others. Core's `beebeeb-continue` owns the two Keychain items, the question macOS
//! asks and the walk past the server; this file decides WHEN each of them happens, and stores what comes out.
//!
//! **Leaving** ([`Engine::settle_shared_card`], with every `publish`). The card follows the session:
//! - a session and its key in memory, and its account known: its card stands, in the place of what stood there;
//! - signed out, or a session Beebeeb no longer accepts: the card goes;
//! - locked: what stands there stays, behind its own question of macOS. Only the card of another account goes: a switch
//!   of account can end behind the lock of the one it came to, whose own card comes with the unlock.
//!
//! The Keychain is only touched by one thread of its own, which does the newest task and drops the ones it overtook, but
//! never a withdrawal. A task holds no token and no key: both are read from the session in memory right before the write,
//! and only while that is still the session the task is about. What is wanted is read and handed in in one hold of the
//! desk, so of two threads the later one saw the later session. So a sign-out that comes in between is always the last
//! word.
//!
//! **Taking** ([`Engine::shared_account`], [`Engine::continue_as`]):
//! 1. the newest card of another app, for the accounts Beebeeb lets this app continue with (asked once per account in a
//!    run of the app; no answer is not a no);
//! 2. the person's yes, with Touch ID or the password of the Mac;
//! 3. a session of this app's OWN, asked on the session of the other app and proven with the account's key (core's
//!    `walk`). The other app's session carries those requests and nothing else, and is never ended;
//! 4. the install a device sign-in has (`device_request::install_device_session`): the turn of the press, the account
//!    behind the new session against the files on this Mac, then the session and its key.
//!
//! Every way out before the install stores nothing and ends the new session; one that could not be ended is owed, as
//! after a sign-out. Only the Mac has the shared Keychain: on every other system there is no [`Shelf`], so nothing is
//! found and nothing is left. A test build has none either, until a test puts one of its own there.
//!
//! Must not: log, return or put in an error a token, a key, a name, an address or an id; touch the Keychain or wait for
//! the server on the window's thread.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use beebeeb_api::flows::LockState;
use beebeeb_continue::{Walked, walk};
use beebeeb_core::auth_flow::continue_as::{APP_SESSION_PATH, ContinueError, LOGOUT_PATH};
use beebeeb_core::auth_flow::{HttpRequest, RequestAuth};
use beebeeb_core::kdf::MasterKey;
use serde_json::json;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::device_request::{DeviceRequestRefused, DeviceSignedIn, Received, device_request_name};
use crate::account::{AccountRuntime, SessionGeneration};
use crate::api_client::ApiClient;
use crate::app::session_revoke::revoke_detached;
use crate::app::{CredentialStores, Engine};
use crate::auth_transport;
use crate::runner::token_fingerprint;
use crate::session::Session;

/// This app, as the server's list of apps names it.
const APP: &str = "drive-macos";

/// This app on its card, as a person knows it.
#[cfg_attr(any(not(target_os = "macos"), test, feature = "test-support"), allow(dead_code))]
const APP_NAME: &str = "Drive";

/// How long the card waits for the server's word on an account. No answer by then is not a no: the card shows, and
/// continuing says what is the matter.
const OFFERED_WITHIN: Duration = Duration::from_secs(2);

/// How long the two things only the server knows of this session may take. The card stands without them.
const LOOK_UP_WITHIN: Duration = Duration::from_secs(30);

/// An account another app of ours on this Mac is signed in to, as that app's card says. No `Debug`: it holds a name, an
/// address and an id.
#[derive(Clone)]
pub struct SharedAccount {
    /// That app: its bundle id, and its name as a person knows it.
    pub holder: String,
    pub holder_name: String,
    pub user_id: String,
    pub email: String,
    pub person_name: Option<String>,
    /// Which card this is: the next one that app leaves has another stamp.
    pub stamp: Uuid,
}

/// Ends a [`Engine::continue_as`] from another thread: the question of macOS leaves the screen, and what came out of it
/// already is not stored. Once set it stays set.
#[derive(Default)]
pub struct ContinueStop {
    #[cfg(target_os = "macos")]
    question: beebeeb_continue::Stop,
    #[cfg(not(target_os = "macos"))]
    stopped: AtomicBool,
}

impl ContinueStop {
    pub fn stop(&self) {
        #[cfg(target_os = "macos")]
        self.question.stop();
        #[cfg(not(target_os = "macos"))]
        self.stopped.store(true, Ordering::SeqCst);
    }

    /// What [`Self::stop`] sets, for everything that comes after the question.
    fn flag(&self) -> &AtomicBool {
        #[cfg(target_os = "macos")]
        {
            self.question.flag()
        }
        #[cfg(not(target_os = "macos"))]
        {
            &self.stopped
        }
    }

    fn is_set(&self) -> bool {
        self.flag().load(Ordering::SeqCst)
    }
}

/// Why nobody was signed in. Nothing was stored for any of them, and a session that was made for it is ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinueRefused {
    /// The person closed the question, or the host stopped.
    Cancelled,
    /// macOS did not recognize them.
    NotConfirmed,
    /// The other app is signed out, or signed in to another account by now.
    HolderSignedOut,
    /// Beebeeb doesn't do this now, for this account or for this app.
    NotOffered,
    /// The other app has to prove its key itself first, which it does when it is opened.
    HolderNotProven,
    Suspended,
    Deleted,
    /// The files on this Mac are another account's.
    OtherAccountHere,
    /// No answer from Beebeeb.
    Offline,
    TooOften,
    /// The session's turn moved since the press (a sign-in, a sign-out).
    Overtaken,
    /// Everything else.
    Failed,
}

impl ContinueRefused {
    /// The refusal's name, for a log line: the kind only.
    // words for the log
    pub fn kind(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::NotConfirmed => "not confirmed",
            Self::HolderSignedOut => "other app signed out",
            Self::NotOffered => "not offered",
            Self::HolderNotProven => "other app not proven",
            Self::Suspended => "account paused",
            Self::Deleted => "account deleted",
            Self::OtherAccountHere => "other account here",
            Self::Offline => "offline",
            Self::TooOften => "rate limited",
            Self::Overtaken => "moved on",
            Self::Failed => "failed",
        }
    }

    fn of_the_walk(error: Option<ContinueError>) -> Self {
        match error {
            None => Self::Offline,
            Some(ContinueError::SessionRefused) => Self::HolderSignedOut,
            Some(ContinueError::ContinueNotOffered | ContinueError::ProductOff) => Self::NotOffered,
            Some(ContinueError::CallerNotProven) => Self::HolderNotProven,
            Some(ContinueError::AccountSuspended) => Self::Suspended,
            Some(ContinueError::AccountDeleted) => Self::Deleted,
            Some(ContinueError::RateLimited { .. }) => Self::TooOften,
            Some(ContinueError::OtherAccount | ContinueError::WrongKey | ContinueError::Unexpected) => Self::Failed,
        }
    }

    fn of_the_install(refused: DeviceRequestRefused) -> Self {
        match refused {
            DeviceRequestRefused::Stopped => Self::Cancelled,
            DeviceRequestRefused::AccountMismatch => Self::OtherAccountHere,
            DeviceRequestRefused::Overtaken => Self::Overtaken,
            _ => Self::Failed,
        }
    }
}

// ── The shared Keychain, behind a trait: the rules below run on every system in a test ──────────────────────────────

/// What came out after the person's yes. The secrets wipe themselves; no `Debug`.
#[cfg_attr(any(not(target_os = "macos"), test, feature = "test-support"), allow(dead_code))]
pub(in crate::app) struct Opened {
    pub(in crate::app) user_id: String,
    /// The token of the other app.
    pub(in crate::app) token: Zeroizing<String>,
    pub(in crate::app) key: MasterKey,
}

/// What this app leaves of itself. No `Debug`: it holds a token.
#[cfg_attr(any(not(target_os = "macos"), test, feature = "test-support"), allow(dead_code))]
pub(in crate::app) struct OwnAccount<'a> {
    pub(in crate::app) app: &'a str,
    pub(in crate::app) api: &'a str,
    pub(in crate::app) user_id: &'a str,
    pub(in crate::app) email: &'a str,
    pub(in crate::app) person_name: Option<&'a str>,
    pub(in crate::app) token: &'a str,
}

/// What this app's own card says already, beside the account. No `Debug`.
#[cfg_attr(any(not(target_os = "macos"), test, feature = "test-support"), allow(dead_code))]
pub(in crate::app) struct OwnCard {
    pub(in crate::app) person_name: Option<String>,
    pub(in crate::app) has_session: bool,
}

/// Where the cards are. Each call may take a moment, and `ask` as long as the person does.
pub(in crate::app) trait Shelf: Send + Sync {
    fn find(&self, own_app: &str, api: &str) -> Option<SharedAccount>;
    fn ask(
        &self,
        found: &SharedAccount,
        api: &str,
        reason: &str,
        stop: &ContinueStop,
    ) -> Result<Opened, ContinueRefused>;
    /// Takes the card away, unless that app left a newer one.
    fn remove(&self, found: &SharedAccount);
    /// This app's own card, when it is of this account.
    fn own(&self, app: &str, api: &str, user_id: &str) -> Option<OwnCard>;
    fn is_left(&self, own: &OwnAccount<'_>) -> bool;
    fn leave(&self, own: &OwnAccount<'_>, key: &MasterKey) -> bool;
    fn note_session(&self, app: &str, token: &str, id: &str);
    fn withdraw(&self, app: &str);
}

/// The Keychain of the Mac. Not in a test build: a test never touches the one of the person who runs it.
#[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
struct Keychain;

#[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
impl Keychain {
    fn card(found: &SharedAccount) -> beebeeb_continue::Found {
        beebeeb_continue::Found {
            holder: found.holder.clone(),
            holder_name: found.holder_name.clone(),
            user_id: found.user_id.clone(),
            email: found.email.clone(),
            person_name: found.person_name.clone(),
            stamp: found.stamp,
        }
    }
}

#[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
impl Shelf for Keychain {
    fn find(&self, own_app: &str, api: &str) -> Option<SharedAccount> {
        beebeeb_continue::find(own_app, api).map(|found| SharedAccount {
            holder: found.holder,
            holder_name: found.holder_name,
            user_id: found.user_id,
            email: found.email,
            person_name: found.person_name,
            stamp: found.stamp,
        })
    }

    fn ask(
        &self,
        found: &SharedAccount,
        api: &str,
        reason: &str,
        stop: &ContinueStop,
    ) -> Result<Opened, ContinueRefused> {
        match beebeeb_continue::ask(&Self::card(found), api, reason, &stop.question) {
            Ok(opened) => Ok(Opened {
                user_id: opened.user_id,
                token: opened.token,
                key: opened.master,
            }),
            Err(beebeeb_continue::Asked::Cancelled) => Err(ContinueRefused::Cancelled),
            Err(beebeeb_continue::Asked::NotConfirmed) => Err(ContinueRefused::NotConfirmed),
            Err(beebeeb_continue::Asked::Gone) => Err(ContinueRefused::HolderSignedOut),
            Err(beebeeb_continue::Asked::Failed) => Err(ContinueRefused::Failed),
        }
    }

    fn remove(&self, found: &SharedAccount) {
        beebeeb_continue::remove(&Self::card(found));
    }

    fn own(&self, app: &str, api: &str, user_id: &str) -> Option<OwnCard> {
        // No app is left out, so this app's own card is among them.
        beebeeb_continue::others("", api, user_id)
            .into_iter()
            .find(|(card, _)| card.holder == app)
            .map(|(card, session)| OwnCard {
                person_name: card.person_name,
                has_session: session.is_some(),
            })
    }

    fn is_left(&self, own: &OwnAccount<'_>) -> bool {
        beebeeb_continue::is_left(
            own.app,
            APP_NAME,
            own.api,
            own.user_id,
            own.email,
            own.person_name,
            own.token,
        )
    }

    fn leave(&self, own: &OwnAccount<'_>, key: &MasterKey) -> bool {
        beebeeb_continue::leave(
            own.app,
            APP_NAME,
            own.api,
            own.user_id,
            own.email,
            own.person_name,
            own.token,
            key,
        )
    }

    fn note_session(&self, app: &str, token: &str, id: &str) {
        beebeeb_continue::note_session(app, token, id);
    }

    fn withdraw(&self, app: &str) {
        beebeeb_continue::withdraw(app);
    }
}

fn shelf_of_this_system() -> Option<Arc<dyn Shelf>> {
    #[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
    {
        Some(Arc::new(Keychain))
    }
    #[cfg(not(all(target_os = "macos", not(any(test, feature = "test-support")))))]
    {
        None
    }
}

// ── This app's own card ─────────────────────────────────────────────────────────────────────────────────────────────

/// The engine's one field for all of this.
pub(in crate::app) struct SharedCard {
    shelf: Mutex<Option<Arc<dyn Shelf>>>,
    desk: Arc<Mutex<Desk>>,
    /// What the server said in this run of the app: may this app continue with the account of this id?
    offered: Mutex<HashMap<String, bool>>,
}

impl Default for SharedCard {
    fn default() -> Self {
        Self {
            shelf: Mutex::new(shelf_of_this_system()),
            desk: Arc::default(),
            offered: Mutex::default(),
        }
    }
}

impl SharedCard {
    fn shelf(&self) -> Option<Arc<dyn Shelf>> {
        locked(&self.shelf).clone()
    }

    fn note_offered(&self, user_id: &str, offered: bool) {
        locked(&self.offered).insert(user_id.to_string(), offered);
    }
}

/// A session, for telling it from another one. The token only as a fingerprint.
#[derive(Clone, PartialEq, Eq)]
struct Whose {
    user_id: String,
    email: String,
    token: u64,
}

#[derive(Clone, PartialEq, Eq)]
enum Wanted {
    CardOf(Whose),
    NoCard,
}

/// What the thread of the cards does next.
enum Task {
    Leave(Whose),
    /// The card once more, with what only the server knows of the session.
    Complete(Whose, LookedUp),
}

struct LookedUp {
    person_name: Option<String>,
    session_id: Option<String>,
}

#[derive(Default)]
struct Desk {
    /// What was asked for last. `None`: nothing in this run of the app yet, or it did not come about.
    wanted: Option<Wanted>,
    /// The account of the card that stands or was asked for last, until it is to go.
    card_of: Option<String>,
    /// The card is to go, before anything else is done. A newer task does not take this back: it may leave nothing.
    withdraw: bool,
    /// The newest task that has not begun.
    next: Option<Task>,
    /// The thread runs.
    at_work: bool,
    /// The last card could not be left: said once, not at every try.
    failed: bool,
}

impl Desk {
    fn want(&mut self, wanted: Wanted) {
        if self.wanted.as_ref() == Some(&wanted) {
            return;
        }
        match &wanted {
            Wanted::CardOf(whose) => {
                // The card of another account goes also when this one's can't be left after all.
                self.withdraw |= self.card_of.as_ref().is_some_and(|card_of| *card_of != whose.user_id);
                self.next = Some(Task::Leave(whose.clone()));
                self.card_of = Some(whose.user_id.clone());
            }
            Wanted::NoCard => {
                self.withdraw = true;
                self.next = None;
                self.card_of = None;
            }
        }
        self.wanted = Some(wanted);
    }
}

/// What the thread of the cards needs of the engine. It holds no secret.
#[derive(Clone)]
struct Clerk {
    shelf: Arc<dyn Shelf>,
    desk: Arc<Mutex<Desk>>,
    acct: Arc<AccountRuntime>,
    /// This app's bundle id: where its card stands.
    app: &'static str,
    api_base: String,
    runtime: tokio::runtime::Handle,
}

impl Clerk {
    /// Puts the thread to work. For whoever set `at_work`.
    fn start(self) {
        let desk = self.desk.clone();
        let started = std::thread::Builder::new()
            .name("shared-card".to_string())
            .spawn(move || self.work());
        if started.is_err() {
            // No thread now: the next `publish` asks again, and a withdrawal stays owed until then.
            let mut desk = locked(&desk);
            desk.wanted = None;
            desk.next = None;
            desk.at_work = false;
        }
    }

    fn work(self) {
        loop {
            let (withdraw, task) = {
                let mut desk = locked(&self.desk);
                let work = (std::mem::take(&mut desk.withdraw), desk.next.take());
                if let (false, None) = work {
                    desk.at_work = false;
                    return;
                }
                work
            };
            // A panic must not leave the desk "at work" for good: no card would ever go away again.
            if catch_unwind(AssertUnwindSafe(|| self.carry_out(withdraw, task))).is_err() {
                self.not_left(None);
                if withdraw {
                    // Perhaps not done: owed, for the thread of the next `publish`.
                    let mut desk = locked(&self.desk);
                    desk.withdraw = true;
                    desk.at_work = false;
                    return;
                }
            }
        }
    }

    fn carry_out(&self, withdraw: bool, task: Option<Task>) {
        if withdraw {
            self.shelf.withdraw(self.app);
            tracing::info!("shared card withdrawn");
        }
        match task {
            Some(Task::Leave(whose)) => self.leave(whose),
            Some(Task::Complete(whose, looked_up)) => self.complete(&whose, &looked_up),
            None => {}
        }
    }

    /// Reads from the session in memory, only while that is still the one of `whose`.
    fn session_of<T>(&self, whose: &Whose, read: impl FnOnce(&Session) -> T) -> Option<T> {
        locked(&self.acct.session)
            .as_ref()
            .filter(|session| token_fingerprint(&session.token) == whose.token)
            .map(read)
    }

    fn leave(&self, whose: Whose) {
        let stands = self.shelf.own(self.app, &self.api_base, &whose.user_id);
        let complete = stands.as_ref().is_some_and(|card| card.has_session);
        // The engine does not know the name the account shows: until the server says it, what the card says stays.
        let person_name = stands.and_then(|card| card.person_name);
        match self.put(&whose, person_name.as_deref()) {
            Put::Stood if complete => {}
            Put::Stood | Put::Written => self.look_up(whose, person_name),
            Put::NotThere => {}
        }
    }

    /// The card of `whose`, unless it stands there already. The session is looked at once more right before the write.
    fn put(&self, whose: &Whose, person_name: Option<&str>) -> Put {
        let Some(token) = self.session_of(whose, |session| Zeroizing::new(session.token.clone())) else {
            self.not_wanted_any_more(whose);
            return Put::NotThere;
        };
        let own = OwnAccount {
            app: self.app,
            api: &self.api_base,
            user_id: &whose.user_id,
            email: &whose.email,
            person_name,
            token: &token,
        };
        if self.shelf.is_left(&own) {
            return Put::Stood;
        }
        let Some(key) = self.session_of(whose, |session| MasterKey::from_bytes(session.master_key)) else {
            self.not_wanted_any_more(whose);
            return Put::NotThere;
        };
        if !self.shelf.leave(&own, &key) {
            self.not_left(Some(whose));
            return Put::NotThere;
        }
        locked(&self.desk).failed = false;
        tracing::info!("shared card left");
        Put::Written
    }

    /// The session went while its card was made: the next `publish` with a session asks for one again.
    fn not_wanted_any_more(&self, whose: &Whose) {
        let mut desk = locked(&self.desk);
        if matches!(&desk.wanted, Some(Wanted::CardOf(wanted)) if wanted == whose) {
            desk.wanted = None;
        }
    }

    /// The Keychain did not take it (this Mac has no password, or the build may not use the group): as above, and the
    /// log hears it once.
    fn not_left(&self, whose: Option<&Whose>) {
        match whose {
            Some(whose) => self.not_wanted_any_more(whose),
            None => locked(&self.desk).wanted = None,
        }
        let said = std::mem::replace(&mut locked(&self.desk).failed, true);
        if !said {
            tracing::warn!("shared card failed");
        }
    }

    /// Asks the server for the name the account shows and for the id of this session, on the engine's runtime: the
    /// thread of the cards never waits for the network, so a sign-out never waits behind it either.
    fn look_up(&self, whose: Whose, person_name: Option<String>) {
        let Some(mut token) = self.session_of(&whose, |session| Zeroizing::new(session.token.clone())) else {
            return;
        };
        let clerk = self.clone();
        self.runtime.spawn(async move {
            let api = ApiClient::new(clerk.api_base.clone(), std::mem::take(&mut *token), [0; 32]);
            let both = futures_util::future::join(api.account_sessions(), api.account_display_name());
            let Ok((sessions, shown)) = tokio::time::timeout(LOOK_UP_WITHIN, both).await else {
                return;
            };
            let session_id = sessions
                .ok()
                .and_then(|list| list.sessions.into_iter().find(|session| session.is_current))
                .map(|session| session.id);
            let looked_up = LookedUp {
                person_name: shown.unwrap_or(person_name),
                session_id,
            };
            clerk.hand_in(whose, looked_up);
        });
    }

    /// What was looked up, as the next task. Of no use when another card, or none, is wanted by now.
    fn hand_in(self, whose: Whose, looked_up: LookedUp) {
        let start = {
            let mut desk = locked(&self.desk);
            let still = matches!(&desk.wanted, Some(Wanted::CardOf(wanted)) if *wanted == whose);
            if !still || desk.next.is_some() {
                return;
            }
            desk.next = Some(Task::Complete(whose, looked_up));
            !std::mem::replace(&mut desk.at_work, true)
        };
        if start {
            self.start();
        }
    }

    fn complete(&self, whose: &Whose, looked_up: &LookedUp) {
        if matches!(self.put(whose, looked_up.person_name.as_deref()), Put::NotThere) {
            return;
        }
        let Some(id) = &looked_up.session_id else { return };
        if let Some(token) = self.session_of(whose, |session| Zeroizing::new(session.token.clone())) {
            self.shelf.note_session(self.app, &token, id);
        }
    }
}

enum Put {
    Stood,
    Written,
    NotThere,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<C: CredentialStores> Engine<C> {
    /// This app's own card follows the session (module doc). Reads memory only and hands a change to the thread of the
    /// cards: `publish` begins with it, also on the window's thread. It never comes after the gate is written, because
    /// the window may act on that at once.
    pub(in crate::app) fn settle_shared_card(&self) {
        let Some(shelf) = self.shared_card.shelf() else { return };
        // Read and handed in in one hold: a thread that read the session before a sign-out never speaks after it.
        let mut desk = locked(&self.shared_card.desk);
        if let Some(wanted) = self.wanted_card(&mut desk) {
            desk.want(wanted);
        }
        self.set_to_work(shelf, desk);
    }

    /// The session the card was made of is over (Beebeeb ended it while its token still stands in the credential store,
    /// or a new sign-in took its place without a key): the card goes, whatever the lock says.
    pub(in crate::app) fn withdraw_shared_card(&self) {
        if let Some(shelf) = self.shared_card.shelf() {
            let mut desk = locked(&self.shared_card.desk);
            desk.want(Wanted::NoCard);
            self.set_to_work(shelf, desk);
        }
    }

    /// `None`: nothing to say now, so what stands there stays (locked, or the account is not named yet).
    fn wanted_card(&self, desk: &mut Desk) -> Option<Wanted> {
        if self.acct.auth_health.is_expired() {
            return Some(Wanted::NoCard);
        }
        match self.lock_state() {
            LockState::SignedOut => return Some(Wanted::NoCard),
            LockState::ScreenLocked | LockState::VaultClosed => {
                return self.card_is_of_another_account(desk).then_some(Wanted::NoCard);
            }
            LockState::Open => {}
        }
        let (token, email) = locked(&self.acct.session)
            .as_ref()
            .map(|session| (token_fingerprint(&session.token), session.email.clone()))?;
        Some(Wanted::CardOf(Whose {
            user_id: locked(&self.session_user_id).clone()?,
            email: email.or_else(|| self.account_email())?,
            token,
        }))
    }

    /// From memory, not from the Keychain: a read that fails while the Mac is locked says nothing about the card.
    fn card_is_of_another_account(&self, desk: &mut Desk) -> bool {
        let Some(now) = locked(&self.session_user_id).clone() else {
            return false;
        };
        if desk.wanted.is_none() && desk.card_of.is_none() && !desk.withdraw {
            // The app came back behind its lock: what stands there is of the account it came back with.
            desk.card_of = Some(now);
            return false;
        }
        desk.card_of.as_ref().is_some_and(|card_of| *card_of != now)
    }

    /// Starts the thread of the cards when there is something to do and it does not run.
    fn set_to_work(&self, shelf: Arc<dyn Shelf>, mut desk: MutexGuard<'_, Desk>) {
        let start = !desk.at_work && (desk.withdraw || desk.next.is_some());
        desk.at_work |= start;
        drop(desk);
        if start {
            Clerk {
                shelf,
                desk: self.shared_card.desk.clone(),
                acct: self.acct.clone(),
                app: self.identity.bundle_identifier(),
                api_base: self.config.api_base.clone(),
                runtime: self.runtime.handle().clone(),
            }
            .start();
        }
    }

    // ── The account of another app ──────────────────────────────────────────────────────────────────────────────────

    /// The account another app of ours on this Mac is signed in to, when this app may continue with it. Asks the person
    /// nothing. BLOCKS on the Keychain, and once per account on the server (at most [`OFFERED_WITHIN`]): never on the
    /// window's thread, and never in a task of this handle's runtime.
    pub fn shared_account(&self) -> Option<SharedAccount> {
        let shelf = self.shared_card.shelf()?;
        let found = shelf.find(self.identity.bundle_identifier(), &self.config.api_base)?;
        self.may_continue_with(&found.user_id).then_some(found)
    }

    /// The server's word on this account, asked without a session: a 404 is a no, "sign in first" is a yes, and both
    /// are kept until the app starts anew. Anything else says nothing about it.
    fn may_continue_with(&self, user_id: &str) -> bool {
        if let Some(offered) = locked(&self.shared_card.offered).get(user_id) {
            return *offered;
        }
        let mut question = HttpRequest::session_post(APP_SESSION_PATH.to_string(), json!({ "account_id": user_id }));
        question.auth = RequestAuth::None;
        let answer = self.runtime.block_on(auth_transport::send_to_within(
            &self.config.api_base,
            &self.client,
            None,
            question,
            Some(OFFERED_WITHIN),
        ));
        match answer.map(|answer| answer.status) {
            Ok(404) => {
                self.shared_card.note_offered(user_id, false);
                false
            }
            Ok(401) => {
                self.shared_card.note_offered(user_id, true);
                true
            }
            _ => true,
        }
    }

    /// Sign in with the account of `found`, for the session turn `turn` the host read at its press (module doc). `stop`
    /// ends it from another thread. BLOCKS as long as the person takes: call it from a thread of its own, never from
    /// the window's thread and never in a task of this handle's runtime.
    pub fn continue_as(
        &self,
        turn: SessionGeneration,
        found: &SharedAccount,
        stop: &ContinueStop,
    ) -> Result<DeviceSignedIn, ContinueRefused> {
        let result = self.continue_as_step(turn, found, stop);
        match &result {
            Ok(_) => tracing::info!("signed in with the account of another app on this computer"),
            Err(refused) => tracing::info!(kind = refused.kind(), "sign-in with another app ended, nothing signed in"),
        }
        self.publish();
        result
    }

    fn continue_as_step(
        &self,
        turn: SessionGeneration,
        found: &SharedAccount,
        stop: &ContinueStop,
    ) -> Result<DeviceSignedIn, ContinueRefused> {
        // The turn first: a yes belongs to the session of its press.
        if !self.acct.session_unchanged_since(turn) {
            return Err(ContinueRefused::Overtaken);
        }
        let shelf = self.shared_card.shelf().ok_or(ContinueRefused::HolderSignedOut)?;
        let reason = format!("sign in to Beebeeb Drive as {}", found.email);
        let opened = shelf.ask(found, &self.config.api_base, &reason, stop)?;
        // The person said yes to the account on the card, and to no other.
        if opened.user_id != found.user_id {
            return Err(ContinueRefused::HolderSignedOut);
        }
        if stop.is_set() {
            return Err(ContinueRefused::Cancelled);
        }
        // The question can stand for minutes: once this app moved on, no session is asked for at all.
        if !self.acct.session_unchanged_since(turn) {
            return Err(ContinueRefused::Overtaken);
        }
        let mut send = |request: &HttpRequest, token: &str| {
            // After a stop only the end of the session that was made still goes out.
            if stop.is_set() && request.path != LOGOUT_PATH {
                return None;
            }
            let sent = auth_transport::send_to(&self.config.api_base, &self.client, Some(token), once_more(request));
            self.runtime.block_on(sent).ok()
        };
        let session = walk(
            APP,
            &self.name_of_this_mac(),
            &found.user_id,
            &opened.token,
            &opened.key,
            &mut send,
        )
        .map_err(|walked| self.not_walked(shelf.as_ref(), found, walked, stop))?;
        if stop.is_set() {
            self.runtime
                .block_on(crate::app::revoke(&self.client, &self.config.api_base, &session.token));
            return Err(ContinueRefused::Cancelled);
        }
        let received = Received {
            token: session.token,
            key: opened.key.to_bytes(),
            by: found.holder_name.clone(),
        };
        self.runtime
            .block_on(self.install_device_session(turn, received, stop.flag()))
            .map_err(ContinueRefused::of_the_install)
    }

    /// The walk ended without a session. What it could not end itself is owed to the server; a card whose session the
    /// server does not know any more is taken away.
    fn not_walked(
        &self,
        shelf: &dyn Shelf,
        found: &SharedAccount,
        walked: Walked,
        stop: &ContinueStop,
    ) -> ContinueRefused {
        if let Some(token) = walked.still_open {
            let _runtime = self.runtime.enter();
            revoke_detached(
                self.client.clone(),
                self.config.api_base.clone(),
                token.to_string(),
                self.owed.clone(),
            );
        }
        let refused = ContinueRefused::of_the_walk(walked.error);
        match refused {
            ContinueRefused::HolderSignedOut => shelf.remove(found),
            ContinueRefused::NotOffered => self.shared_card.note_offered(&found.user_id, false),
            _ => {}
        }
        if stop.is_set() { ContinueRefused::Cancelled } else { refused }
    }

    /// What the new session is called in the list of devices. Core refuses a name that is empty or holds a control
    /// character.
    fn name_of_this_mac(&self) -> String {
        device_request_name(self.identity)
            .map(|name| name.chars().filter(|c| !c.is_control()).collect::<String>())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "Mac".to_string())
    }

    /// Test builds only: a shelf of the test's own.
    #[cfg(test)]
    fn use_shelf_for_test(&self, shelf: Arc<dyn Shelf>) {
        *locked(&self.shared_card.shelf) = Some(shelf);
    }
}

/// `request` once more: core lends it, and the transport takes one of its own. No request of the walk carries a confirm
/// token.
fn once_more(request: &HttpRequest) -> HttpRequest {
    let mut copy = HttpRequest::session_post(request.path.clone(), serde_json::Value::Null);
    copy.method = request.method;
    copy.body = request.body.clone();
    copy.auth = request.auth;
    copy
}

#[cfg(test)]
#[path = "continue_as_tests.rs"]
mod tests;
