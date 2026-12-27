//! "Continue as", on every system: the shared Keychain is a shelf of this file's own, the server is the fake account
//! with the one route it lacks (`app-session`), and everything between them is the engine's own code and core's walk.
//! Every account, name and token is invented.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicUsize};
use std::sync::mpsc;
use std::time::Instant;

use super::*;
use crate::account::SessionTransition;
use crate::account_binding::Identity;
use crate::app::EngineConfig;
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::signin::gate::GateState;
use crate::signin::memory_store::MemoryCredentials;
use crate::state_db::StateDb;
use crate::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use crate::test_api::{FakeApi, Reply, Request};

type TestEngine = Engine<MemoryCredentials>;

const HOLDER_TOKEN: &str = "the session of the other app";
const APP_SESSION: &str = "POST /api/v1/auth/app-session";
const LOGOUT: &str = "POST /api/v1/auth/logout";
/// The longest a step of a test waits for the other side.
const WAIT: Duration = Duration::from_secs(10);

/// What stands on the shelf of this app itself.
#[derive(Clone, PartialEq, Eq)]
struct Left {
    user_id: String,
    email: String,
    person_name: Option<String>,
    token: String,
    key: [u8; 32],
    session: Option<String>,
}

/// The question, held up: the test hears that it is asked, and lets it be answered.
struct Held {
    asked: mpsc::Sender<()>,
    answer: mpsc::Receiver<()>,
}

/// The shared Keychain of a test.
#[derive(Default)]
struct TestShelf {
    found: Mutex<Option<SharedAccount>>,
    /// Behind the question: the account, and its key.
    behind: Mutex<Option<(String, [u8; 32])>>,
    held: Mutex<Option<Held>>,
    removed: AtomicUsize,
    own: Mutex<Option<Left>>,
    writes: AtomicUsize,
    withdrawals: AtomicUsize,
}

impl Shelf for TestShelf {
    fn find(&self, _own_app: &str, _api: &str) -> Option<SharedAccount> {
        locked(&self.found).clone()
    }

    fn ask(
        &self,
        _found: &SharedAccount,
        _api: &str,
        reason: &str,
        _stop: &ContinueStop,
    ) -> Result<Opened, ContinueRefused> {
        assert!(reason.starts_with("sign in to Beebeeb Drive as "));
        if let Some(held) = locked(&self.held).take() {
            held.asked.send(()).expect("the test waits for the question");
            held.answer.recv_timeout(WAIT).expect("the test answers the question");
        }
        // The answer comes out also after a stop, the worst case: what comes after the question looks for itself.
        let (user_id, key) = locked(&self.behind).clone().ok_or(ContinueRefused::HolderSignedOut)?;
        Ok(Opened {
            user_id,
            token: Zeroizing::new(HOLDER_TOKEN.to_string()),
            key: MasterKey::from_bytes(key),
        })
    }

    fn remove(&self, _found: &SharedAccount) {
        self.removed.fetch_add(1, Ordering::SeqCst);
        *locked(&self.found) = None;
    }

    fn own(&self, _app: &str, _api: &str, user_id: &str) -> Option<OwnCard> {
        locked(&self.own)
            .as_ref()
            .filter(|left| left.user_id == user_id)
            .map(|left| OwnCard {
                person_name: left.person_name.clone(),
                has_session: left.session.is_some(),
            })
    }

    fn is_left(&self, own: &OwnAccount<'_>) -> bool {
        locked(&self.own).as_ref().is_some_and(|left| {
            left.user_id == own.user_id
                && left.email == own.email
                && left.person_name.as_deref() == own.person_name
                && left.token == own.token
        })
    }

    fn leave(&self, own: &OwnAccount<'_>, key: &MasterKey) -> bool {
        self.writes.fetch_add(1, Ordering::SeqCst);
        *locked(&self.own) = Some(Left {
            user_id: own.user_id.to_string(),
            email: own.email.to_string(),
            person_name: own.person_name.map(str::to_string),
            token: own.token.to_string(),
            key: *key.to_bytes(),
            session: None,
        });
        true
    }

    fn note_session(&self, _app: &str, token: &str, id: &str) {
        if let Some(left) = locked(&self.own).as_mut().filter(|left| left.token == token) {
            left.session = Some(id.to_string());
        }
    }

    fn withdraw(&self, _app: &str) {
        self.withdrawals.fetch_add(1, Ordering::SeqCst);
        *locked(&self.own) = None;
    }
}

/// What the route `app-session` does in a test.
struct Route {
    /// The answer to the question without a session ("may this account continue here?").
    offered: AtomicU16,
    /// The account the new session is of.
    session_of: Mutex<String>,
    /// Stopped while the new session is being made.
    stops: Mutex<Option<Arc<ContinueStop>>>,
    /// The handle whose session turn moves while the new session is being made.
    moves: Mutex<Option<Arc<TestEngine>>>,
}

/// One handle on the fake account, with a card of another app on the shelf, and a local state database of its own (none
/// on disk until a test makes one).
struct Rig {
    engine: Arc<TestEngine>,
    account: Arc<FakeAccount>,
    fake: FakeApi,
    shelf: Arc<TestShelf>,
    route: Arc<Route>,
    local_state: PathBuf,
    _dir: tempfile::TempDir,
}

fn rig(name: &str) -> Rig {
    let (mut account, _phrase) =
        FakeAccount::register(&format!("{name}@example.eu"), "an invented password", TEST_PHRASE);
    // Core reads the id of an account as a UUID, as the server's is.
    account.user_id = Uuid::new_v4().to_string();
    let account = Arc::new(account);
    let route = Arc::new(Route {
        offered: AtomicU16::new(401),
        session_of: Mutex::new(account.user_id.clone()),
        stops: Mutex::default(),
        moves: Mutex::default(),
    });
    let rest = account_handler(account.clone());
    let (of_account, of_route) = (account.clone(), route.clone());
    let fake = FakeApi::start(Arc::new(move |request: &Request| match request.route().as_str() {
        APP_SESSION => match request.bearer() {
            None => Reply::error(of_route.offered.load(Ordering::SeqCst), "invented"),
            Some(HOLDER_TOKEN) => {
                if let Some(stop) = locked(&of_route.stops).as_ref() {
                    stop.stop();
                }
                if let Some(engine) = locked(&of_route.moves).take() {
                    let _writing = engine.writes.write().unwrap();
                    engine
                        .acct
                        .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
                }
                Reply::json(
                    201,
                    json!({
                        "session_id": Uuid::new_v4().to_string(),
                        "session_token": of_account.session_token,
                        "key_state": "legacy",
                        "user_id": locked(&of_route.session_of).clone(),
                        "email": of_account.email,
                    }),
                )
            }
            Some(_) => Reply::error(401, "unauthorized"),
        },
        // An account without a public key: core goes on with the recovery check, which the fake account answers.
        "POST /api/v1/auth/key-proof/start" => Reply::error(409, "key_binding_missing"),
        _ => rest(request),
    }));
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: format!("continue-as-{name}"),
        state_dir: crate::state_paths::init_for_test(),
        api_base: fake.base.clone(),
    };
    let engine = Arc::new(Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the handle opens"));
    let dir = tempfile::tempdir().unwrap();
    let local_state = dir.path().join("state.db");
    engine.use_local_state_for_test(local_state.clone());
    let shelf = Arc::new(TestShelf::default());
    *locked(&shelf.found) = Some(SharedAccount {
        holder: "the.other.app".to_string(),
        holder_name: "Pass".to_string(),
        user_id: account.user_id.clone(),
        email: account.email.clone(),
        person_name: Some("An Invented Name".to_string()),
        stamp: Uuid::new_v4(),
    });
    *locked(&shelf.behind) = Some((account.user_id.clone(), account.master_key));
    engine.use_shelf_for_test(shelf.clone());
    Rig {
        engine,
        account,
        fake,
        shelf,
        route,
        local_state,
        _dir: dir,
    }
}

impl Rig {
    fn found(&self) -> SharedAccount {
        self.engine.shared_account().expect("the card of the other app is found")
    }

    fn continue_as(&self, stop: &ContinueStop) -> Result<DeviceSignedIn, ContinueRefused> {
        self.engine
            .continue_as(self.engine.session_turn(), &self.found(), stop)
    }

    /// The tokens the requests on `route` were sent with.
    fn tokens_on(&self, route: &str) -> Vec<Option<String>> {
        self.fake
            .requests()
            .iter()
            .filter(|request| request.route() == route)
            .map(|request| request.bearer().map(str::to_string))
            .collect()
    }

    fn stored_token(&self) -> Option<String> {
        self.engine
            .vault()
            .session_token()
            .unwrap()
            .map(|token| token.expose_for_request().to_string())
    }

    /// The card stays as it is.
    fn nothing_wanted(&self) -> bool {
        let mut desk = locked(&self.engine.shared_card.desk);
        self.engine.wanted_card(&mut desk).is_none()
    }

    fn nothing_stored(&self) {
        assert_eq!(self.stored_token(), None, "no session token was stored");
        assert!(locked(&self.engine.acct.session).is_none(), "no key is in memory");
        assert_eq!(self.engine.gate(), GateState::SignedOut);
    }

    /// The new session was ended, once and on its own token.
    fn new_session_ended(&self) {
        assert_eq!(self.tokens_on(LOGOUT), [Some(self.account.session_token.clone())]);
    }

    /// The session of the other app carried the question for a session, and nothing else.
    fn holder_left_alone(&self) {
        for request in self.fake.requests() {
            if request.bearer() == Some(HOLDER_TOKEN) {
                assert_eq!(request.route(), APP_SESSION);
            }
        }
    }

    fn wait_for(&self, what: &str, holds: impl Fn(&TestShelf) -> bool) {
        let until = Instant::now() + WAIT;
        while !holds(&self.shelf) {
            assert!(Instant::now() < until, "waited for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn continue_as_signs_in_with_the_key() {
    let rig = rig("continue-signs-in");
    let signed_in = rig.continue_as(&ContinueStop::default());
    assert_eq!(
        signed_in,
        Ok(DeviceSignedIn {
            by: "Pass".to_string(),
            vault_unlocked: true,
        })
    );
    assert_eq!(rig.stored_token().as_deref(), Some(rig.account.session_token.as_str()));
    let in_memory = locked(&rig.engine.acct.session)
        .as_ref()
        .map(|session| session.master_key);
    assert_eq!(in_memory, Some(rig.account.master_key));
    assert_eq!(rig.engine.gate(), GateState::Ready);
    assert!(rig.tokens_on(LOGOUT).is_empty(), "no session was ended");
    rig.holder_left_alone();
}

/// The files on this Mac are another account's: refused, the new session ended, the files as they were.
#[test]
fn continue_as_refuses_another_account_than_the_files_here() {
    let rig = rig("continue-other-files");
    let other = Identity::new(Some("an-invented-other-user"), Some("someone-else@example.eu"));
    StateDb::open(&rig.local_state).unwrap().set_owner(&other).unwrap();
    assert_eq!(
        rig.continue_as(&ContinueStop::default()),
        Err(ContinueRefused::OtherAccountHere)
    );
    rig.nothing_stored();
    rig.new_session_ended();
    rig.holder_left_alone();
    let Ok(db) = StateDb::open_read_only(&rig.local_state) else {
        panic!("the local data is still there");
    };
    assert_eq!(db.owner().unwrap(), Some(other));
}

/// A sign-out while the question is up: the yes that comes after it signs nobody in.
#[test]
fn continue_as_stores_nothing_after_a_sign_out_during_the_question() {
    let rig = rig("continue-sign-out");
    let found = rig.found();
    let (asked_tx, asked) = mpsc::channel();
    let (answer, answer_rx) = mpsc::channel();
    *locked(&rig.shelf.held) = Some(Held {
        asked: asked_tx,
        answer: answer_rx,
    });
    let turn = rig.engine.session_turn();
    let engine = rig.engine.clone();
    let running = std::thread::spawn(move || engine.continue_as(turn, &found, &ContinueStop::default()));
    asked.recv_timeout(WAIT).expect("the question is asked");
    rig.engine.sign_out_keeping_local_data().expect("signed out");
    answer.send(()).unwrap();
    assert_eq!(running.join().unwrap(), Err(ContinueRefused::Overtaken));
    rig.nothing_stored();
    assert_eq!(rig.tokens_on(APP_SESSION), [None], "no session was asked for");
}

/// This app moved on while the new session was being made: that session is ended, and nothing of it is stored.
#[test]
fn continue_as_ends_the_session_it_made_once_the_turn_moved() {
    let rig = rig("continue-turn-moved");
    *locked(&rig.route.moves) = Some(rig.engine.clone());
    assert_eq!(
        rig.continue_as(&ContinueStop::default()),
        Err(ContinueRefused::Overtaken)
    );
    rig.nothing_stored();
    rig.new_session_ended();
    rig.holder_left_alone();
}

/// The other app is signed in to another account than the page showed: behind the question by now, or at the server.
#[test]
fn continue_as_refuses_another_account_than_the_page_showed() {
    let behind = rig("continue-other-behind");
    *locked(&behind.shelf.behind) = Some((Uuid::new_v4().to_string(), [7; 32]));
    assert_eq!(
        behind.continue_as(&ContinueStop::default()),
        Err(ContinueRefused::HolderSignedOut)
    );
    behind.nothing_stored();
    assert_eq!(behind.tokens_on(APP_SESSION), [None], "no session was asked for");

    let at_the_server = rig("continue-other-server");
    *locked(&at_the_server.route.session_of) = Uuid::new_v4().to_string();
    assert_eq!(
        at_the_server.continue_as(&ContinueStop::default()),
        Err(ContinueRefused::Failed)
    );
    at_the_server.nothing_stored();
    at_the_server.new_session_ended();
    at_the_server.holder_left_alone();
}

/// A key that is not the account's: the server refuses its proof, and nothing of it stays.
#[test]
fn continue_as_refuses_a_key_of_another_account() {
    let rig = rig("continue-other-key");
    *locked(&rig.shelf.behind) = Some((rig.account.user_id.clone(), [7; 32]));
    assert_eq!(
        rig.continue_as(&ContinueStop::default()),
        Err(ContinueRefused::Failed)
    );
    rig.nothing_stored();
    rig.new_session_ended();
}

/// A stop signs nobody in: during the question nothing is asked of the server, and while the session is made that
/// session is ended.
#[test]
fn continue_as_stops() {
    let during_the_question = rig("continue-stop-question");
    let stopped = ContinueStop::default();
    stopped.stop();
    assert_eq!(
        during_the_question.continue_as(&stopped),
        Err(ContinueRefused::Cancelled)
    );
    during_the_question.nothing_stored();
    assert_eq!(during_the_question.tokens_on(APP_SESSION), [None]);

    let while_it_is_made = rig("continue-stop-walk");
    let stop = Arc::new(ContinueStop::default());
    *locked(&while_it_is_made.route.stops) = Some(stop.clone());
    assert_eq!(while_it_is_made.continue_as(&stop), Err(ContinueRefused::Cancelled));
    while_it_is_made.nothing_stored();
    while_it_is_made.new_session_ended();
    while_it_is_made.holder_left_alone();
}

/// The server's no is kept for this run of the app; no answer is not a no.
#[test]
fn shared_account_is_there_unless_the_server_says_no() {
    let rig = rig("continue-offered");
    rig.route.offered.store(404, Ordering::SeqCst);
    assert!(rig.engine.shared_account().is_none());
    rig.route.offered.store(401, Ordering::SeqCst);
    assert!(rig.engine.shared_account().is_none());
    assert_eq!(rig.tokens_on(APP_SESSION), [None], "asked once");

    let Rig { engine, fake, .. } = self::rig("continue-no-answer");
    drop(fake);
    assert!(engine.shared_account().is_some());
}

/// This app's own card follows the session: it is left at a sign-in with this session's key, it stays at a lock, and a
/// sign-out takes it away.
#[test]
fn own_card_follows_the_session() {
    let rig = rig("continue-own-card");
    rig.continue_as(&ContinueStop::default()).expect("signed in");
    rig.wait_for("the card", |shelf| locked(&shelf.own).is_some());
    {
        let own = locked(&rig.shelf.own);
        let left = own.as_ref().unwrap();
        assert_eq!(left.user_id, rig.account.user_id);
        assert_eq!(left.email, rig.account.email);
        assert_eq!(left.token, rig.account.session_token);
        assert_eq!(left.key, rig.account.master_key);
    }
    let taken_away = rig.shelf.withdrawals.load(Ordering::SeqCst);
    rig.engine.lock();
    assert!(rig.nothing_wanted(), "a lock says nothing about the card");
    assert_eq!(rig.shelf.withdrawals.load(Ordering::SeqCst), taken_away);
    rig.engine.sign_out_keeping_local_data().expect("signed out");
    rig.wait_for("the card to go", |shelf| locked(&shelf.own).is_none());
    assert_eq!(rig.shelf.writes.load(Ordering::SeqCst), 1);
    assert_eq!(rig.shelf.removed.load(Ordering::SeqCst), 0, "the other app's card stands");
}

/// A switch to another account can end behind the lock of that account: the card of the one before goes at once. A lock
/// of the account itself leaves its card.
#[test]
fn own_card_goes_when_another_account_is_behind_the_lock() {
    let rig = rig("continue-own-switched");
    rig.continue_as(&ContinueStop::default()).expect("signed in");
    rig.wait_for("the card", |shelf| locked(&shelf.own).is_some());
    rig.engine.lock_screen().expect("locked");
    assert!(rig.nothing_wanted(), "the card of this account stays");
    rig.engine.remember_session_user_id(Some(Uuid::new_v4().to_string()));
    rig.engine.publish();
    rig.wait_for("the card to go", |shelf| locked(&shelf.own).is_none());
    assert!(rig.nothing_wanted(), "asked for once");
}

/// A session the server ended takes the card away, also when the stored token still stands.
#[test]
fn own_card_goes_when_the_server_ends_the_session() {
    let rig = rig("continue-own-ended");
    rig.continue_as(&ContinueStop::default()).expect("signed in");
    rig.wait_for("the card", |shelf| locked(&shelf.own).is_some());
    rig.engine.note_call_for_test(true);
    assert!(rig.engine.close_ended_session().is_some());
    assert!(rig.stored_token().is_some());
    rig.wait_for("the card to go", |shelf| locked(&shelf.own).is_none());
}
