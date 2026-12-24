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

/// What the spy was asked, as (title, body) of each post, and how many prompts.
#[derive(Default)]
struct Log {
    posted: Vec<(String, String)>,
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
    fn post(&self, _: Kind, words: &Words) -> bool {
        self.log
            .lock()
            .unwrap()
            .posted
            .push((words.title.to_string(), words.body.to_string()));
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
