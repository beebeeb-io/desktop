//! The Mac delivery of the engine's notices, through the host's own notice path (`LiveEngine::drain`) with a spy in
//! the place of `UNUserNotificationCenter`. The real centre needs a signed app bundle: only the signed app proves it.

use std::sync::{Arc, Mutex, mpsc};

use beebeeb_engine::app::{Engine, EngineConfig};
use beebeeb_engine::config::DesktopConfig;
use beebeeb_engine::host::{ChannelHost, HostMessage, Notice};
use beebeeb_engine::signin::memory_store::MemoryCredentials;

use super::*;
use crate::engine_host::LiveEngine;
use crate::engine_host::open::{self, Opened};

/// What the spy was asked, as (title, body) of each post, the kind's name each went along as, and how many prompts.
#[derive(Default)]
struct Log {
    posted: Vec<(String, String)>,
    kinds: Vec<&'static str>,
    prompts: usize,
}

struct Spy {
    status: Mutex<Auth>,
    /// What the person answers a prompt.
    grants: bool,
    log: Mutex<Log>,
}

impl Spy {
    fn new(status: Auth, grants: bool) -> Arc<Self> {
        Arc::new(Self {
            status: Mutex::new(status),
            grants,
            log: Mutex::new(Log::default()),
        })
    }
    fn posted(&self) -> Vec<(String, String)> {
        self.log.lock().unwrap().posted.clone()
    }
    fn kinds(&self) -> Vec<&'static str> {
        self.log.lock().unwrap().kinds.clone()
    }
}

impl Center for Spy {
    fn status(&self) -> Auth {
        *self.status.lock().unwrap()
    }
    fn read_status(&self, done: Box<dyn FnOnce(Auth) + Send>) {
        done(self.status());
    }
    fn authorize(&self, done: Box<dyn FnOnce(bool) + Send>) {
        self.log.lock().unwrap().prompts += 1;
        done(self.grants);
    }
    fn post(&self, kind: Kind, words: &Words) -> bool {
        let mut log = self.log.lock().unwrap();
        log.posted.push((words.title.to_string(), words.body.to_string()));
        log.kinds.push(kind.key());
        true
    }
}

fn install(spy: &Arc<Spy>) {
    let center: Arc<dyn Center> = spy.clone();
    SPY.with(|s| *s.borrow_mut() = Some(center));
}

/// The settings file of the test sandbox is one for the whole process: tests that change it run one at a time.
static CONFIG: Mutex<()> = Mutex::new(());

fn live() -> (Arc<LiveEngine<MemoryCredentials>>, mpsc::Sender<HostMessage>) {
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "notify-test-slot".into(),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: open::ApiBase::engine_default().origin().to_string(),
    };
    let engine = Engine::open(crate::shell::identity::engine_identity(), config, host, MemoryCredentials::default()).expect("the engine opens");
    engine.restore();
    let engine = Arc::new(engine);
    let (reports, messages) = mpsc::channel();
    let opened = Opened {
        engine: engine.clone(),
        identity: crate::shell::identity::engine_identity(),
        gate: engine.gate(),
    };
    (Arc::new(LiveEngine::new(&opened, messages)), reports)
}

/// Runs `body` with this process's switches set by `set`, then puts the file back.
fn with_switches(set: impl FnOnce(&mut DesktopConfig), body: impl FnOnce()) {
    let _one = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    let id = crate::shell::identity::engine_identity();
    let before = DesktopConfig::load_for(id).unwrap_or_default();
    DesktopConfig::update_for(id, |c| {
        // Every alert on, so a test names only the switch it turns off (the file's defaults are not the test's).
        c.notify_allow = true;
        c.notify_sync_complete = true;
        c.notify_needs_decision = true;
        c.notify_local_space = true;
        c.notify_backup_attention = true;
        set(c);
        (true, ())
    })
    .expect("the sandbox settings file is written");
    body();
    DesktopConfig::update_for(id, |c| {
        *c = before.clone();
        (true, ())
    })
    .expect("the sandbox settings file is put back");
}

fn drain_one(notice: Notice) {
    let (live, reports) = live();
    reports.send(HostMessage::Notice(notice)).unwrap();
    assert_eq!(live.drain(), 1);
}

#[test]
fn a_notice_reaches_the_mac_with_the_boards_words() {
    let spy = Spy::new(Auth::Allowed, true);
    install(&spy);
    with_switches(
        |c| {
            c.notify_allow = true;
            c.notify_sync_complete = true;
        },
        || drain_one(Notice::SyncComplete),
    );
    let posted = spy.posted();
    assert_eq!(posted.len(), 1, "one banner");
    assert_eq!(posted[0].0, "Sync finished");
    assert!(
        posted[0].1.contains("this Mac"),
        "the Mac's word, not the PC's: {}",
        posted[0].1
    );
}

#[test]
fn the_master_switch_off_posts_nothing() {
    let spy = Spy::new(Auth::Allowed, true);
    install(&spy);
    with_switches(
        |c| {
            c.notify_allow = false;
            c.notify_sync_complete = true;
        },
        || drain_one(Notice::SyncComplete),
    );
    assert!(spy.posted().is_empty());
}

#[test]
fn the_kinds_switch_off_posts_nothing_and_the_others_still_post() {
    let spy = Spy::new(Auth::Allowed, true);
    install(&spy);
    with_switches(
        |c| {
            c.notify_allow = true;
            c.notify_sync_complete = false;
            c.notify_needs_decision = true;
        },
        || {
            drain_one(Notice::SyncComplete);
            drain_one(Notice::Conflict {
                file_name: "salary-2026.xlsx".into(),
            });
        },
    );
    let posted = spy.posted();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].0, "Files need a decision");
}

#[test]
fn what_a_person_named_never_reaches_a_banner() {
    let spy = Spy::new(Auth::Allowed, true);
    install(&spy);
    with_switches(
        |c| c.notify_allow = true,
        || {
            drain_one(Notice::Conflict {
                file_name: "salary-2026.xlsx".into(),
            });
            drain_one(Notice::BackupRefusal {
                message: "/Users/anna/Private/tax.pdf was not deleted".into(),
            });
        },
    );
    for (title, body) in spy.posted() {
        assert!(!format!("{title}{body}").contains("salary") && !format!("{title}{body}").contains("anna"));
    }
}

#[test]
fn macos_saying_no_posts_nothing_and_the_pane_knows() {
    let spy = Spy::new(Auth::Denied, false);
    install(&spy);
    assert!(!allowed(), "denied in macOS: Settings says so");
    with_switches(|c| c.notify_allow = true, || drain_one(Notice::SyncComplete));
    assert!(spy.posted().is_empty());
    assert_eq!(spy.log.lock().unwrap().prompts, 0, "no prompt after a no");
}

#[test]
fn the_first_notice_asks_once_then_posts_when_granted_and_stays_quiet_when_refused() {
    let granted = Spy::new(Auth::NotDetermined, true);
    install(&granted);
    with_switches(|c| c.notify_allow = true, || drain_one(Notice::SyncComplete));
    assert_eq!(granted.log.lock().unwrap().prompts, 1);
    assert_eq!(granted.posted().len(), 1);

    let refused = Spy::new(Auth::NotDetermined, false);
    install(&refused);
    with_switches(|c| c.notify_allow = true, || drain_one(Notice::SyncComplete));
    assert_eq!(refused.log.lock().unwrap().prompts, 1);
    assert!(refused.posted().is_empty());
}

#[test]
fn a_switch_off_never_prompts() {
    let spy = Spy::new(Auth::NotDetermined, true);
    install(&spy);
    with_switches(|c| c.notify_allow = false, || drain_one(Notice::SyncComplete));
    assert_eq!(spy.log.lock().unwrap().prompts, 0, "nothing to show, so nothing to ask");
}

#[test]
fn turning_allow_on_asks_macos() {
    let spy = Spy::new(Auth::NotDetermined, true);
    install(&spy);
    ask_permission();
    assert_eq!(spy.log.lock().unwrap().prompts, 1);
}

/// Finder shows nothing of a move's answer: the app says that only the person can open what they moved into a shared
/// folder. A switch of another kind does not silence it.
#[test]
fn a_move_into_a_shared_folder_is_told_with_the_sentence_of_a_new_file() {
    let spy = Spy::new(Auth::Allowed, true);
    install(&spy);
    with_switches(|c| c.notify_sync_complete = false, || drain_one(Notice::MovedOwnerOnly));
    let posted = spy.posted();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].1, beebeeb_engine::owner_keys::OWNER_ONLY_NOTICE);
}

// A click on a banner: the route queue is the process's one (`CLICKS`), so the click tests run one at a time.
static ONE_CLICK_TEST: Mutex<()> = Mutex::new(());

fn click_test_lock() -> std::sync::MutexGuard<'static, ()> {
    let one = ONE_CLICK_TEST.lock().unwrap_or_else(|e| e.into_inner());
    while take_route().is_some() {}
    one
}

/// Every kind of notice: its name goes along in `userInfo`, and a click with that name opens its place. A
/// conflict and a problem open Activity (Sync history), "only yours" opens W17's question (Shared), and
/// everything else opens Home (Files).
#[test]
fn each_kind_goes_along_and_a_click_opens_its_place() {
    use crate::shell::app::Section;

    let _one = click_test_lock();
    let spy = Spy::new(Auth::Allowed, true);
    install(&spy);
    type Case = (fn() -> Notice, Kind, Route);
    let cases: Vec<Case> = vec![
        (|| Notice::SyncComplete, Kind::SyncFinished, Route::section(Section::Files)),
        (
            || Notice::QuotaWarning {
                usage_bytes: 1,
                limit_bytes: 2,
            },
            Kind::LocalSpace,
            Route::section(Section::Files),
        ),
        (
            || Notice::Conflict {
                file_name: "salary-2026.xlsx".into(),
            },
            Kind::NeedsDecision,
            Route::section(Section::SyncHistory),
        ),
        (
            || Notice::BackupRefusal {
                message: "/Users/anna/Private/tax.pdf was not deleted".into(),
            },
            Kind::ServiceFolder,
            Route::section(Section::SyncHistory),
        ),
        (
            || Notice::ServiceFolderRefused,
            Kind::ServiceFolder,
            Route::section(Section::SyncHistory),
        ),
        (
            || Notice::DeleteRefused { shared: false },
            Kind::DeleteRefused,
            Route::section(Section::SyncHistory),
        ),
        (
            || Notice::DeleteRefused { shared: true },
            Kind::SomebodyElses,
            Route::section(Section::SyncHistory),
        ),
        (
            || Notice::MovedOwnerOnly,
            Kind::MovedOwnerOnly,
            Route::section(Section::Shared),
        ),
        (|| Notice::NowInFiles, Kind::NowInFiles, Route::section(Section::Files)),
    ];
    with_switches(|c| c.notify_allow = true, || {
        for (notice, kind, place) in &cases {
            drain_one(notice());
            assert_eq!(
                spy.kinds().last().copied(),
                Some(kind.key()),
                "the kind goes along for {kind:?}"
            );
            click_key(kind.key());
            assert_eq!(take_route(), Some(place.clone()), "the click opens the place of {kind:?}");
        }
    });
    assert!(take_route().is_none(), "one route per click");
}

/// The kinds no `Notice` raises yet: security and a sign-in request open Home; a backup that needs attention
/// is a problem and opens Activity.
#[test]
fn the_kinds_no_notice_raises_yet_open_their_place_too() {
    use crate::shell::app::Section;

    let _one = click_test_lock();
    for (kind, place) in [
        (Kind::Security, Route::section(Section::Files)),
        (Kind::SignInRequest, Route::section(Section::Files)),
        (Kind::BackupAttention, Route::section(Section::SyncHistory)),
    ] {
        click_key(kind.key());
        assert_eq!(take_route(), Some(place), "{kind:?}");
    }
    assert!(take_route().is_none());
}

#[test]
fn a_click_on_a_notice_nobody_knows_opens_nothing() {
    let _one = click_test_lock();
    click_key("something-else");
    assert!(take_route().is_none());
}

/// `userInfo` carries the kind's name and nothing a person named: the keys are the fixed names of the kinds.
#[test]
fn the_kinds_key_carries_no_name_or_id_of_a_file() {
    let keys = [
        "security",
        "sign-in-request",
        "sync-finished",
        "needs-decision",
        "local-space",
        "backup-attention",
        "service-folder",
        "delete-refused",
        "somebody-elses",
        "moved-owner-only",
        "not-shared-yet",
    ];
    for key in keys {
        let kind = Kind::from_key(key).expect("every key names a kind");
        assert_eq!(kind.key(), key);
        assert!(kind.key().chars().all(|c| c.is_ascii_lowercase() || c == '-'));
        assert!(!format!("{}{}", KIND_KEY, kind.key()).contains("salary"));
    }
    assert_eq!(Kind::from_key("conflict"), None);
}
