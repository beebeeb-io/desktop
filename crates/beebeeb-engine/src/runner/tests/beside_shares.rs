//! Beside a long queue step: what others put in a shared folder comes in, one look at a time, and a first list that came
//! with the pull before the step is told in that step, once.

use super::*;
use crate::test_api::fake_shared::{MINE, PLAN, SharedDrive, Uploaded};
use crate::transfer_progress::FirstList;

const OFTEN: Duration = Duration::from_millis(50);
const NEVER: Duration = Duration::from_secs(3600);

struct Quiet;

impl EngineHost for Quiet {
    fn event(&self, _event: EngineEvent) {}
    fn notify(&self, _notice: Notice) -> Result<(), String> {
        Ok(())
    }
}

struct Pc {
    drive: SharedDrive,
    beside: BesidePull,
    _dir: tempfile::TempDir,
}

impl Pc {
    /// A PC that has no list yet.
    fn new() -> Self {
        let drive = SharedDrive::start(Uploaded::WithoutMetadata);
        let dir = tempfile::tempdir().unwrap();
        let sync_root = dir.path().join("Beebeeb");
        std::fs::create_dir_all(&sync_root).unwrap();
        let db = Arc::new(StateDb::open(dir.path().join("state.db")).unwrap());
        let (token, key) = (drive.member.session_token.clone(), drive.member.master_key);
        let api = Arc::new(ApiClient::new(drive.api.base.clone(), token, key));
        let beside = BesidePull {
            bridge: Arc::new(EngineBridge::new(&crate::identity::TEST, db, api)),
            sync_root,
            state: Arc::new(LoopState::default()),
            paused: Arc::new(AtomicBool::new(false)),
            tracker: Arc::new(StatusTracker::new(None)),
            app: Arc::new(Quiet),
            live: Arc::new(LiveLink::default()),
            pulled: Arc::new(AtomicBool::new(false)),
            shares: Default::default(),
            #[cfg(target_os = "windows")]
            kept: Default::default(),
        };
        Self { drive, beside, _dir: dir }
    }

    /// A PC whose first tick is over.
    async fn synced() -> Self {
        let pc = Self::new();
        sync_tick_outcome(&pc.beside.bridge, &pc.beside.sync_root).await.unwrap();
        pc.beside.bridge.refresh_shared_roots().await.unwrap();
        pc.beside.pulled.store(true, Ordering::SeqCst);
        pc
    }

    fn version(&self) -> i64 {
        self.beside.bridge.db().get_file_contract_state(PLAN).unwrap().unwrap().current_version
    }

    /// How often the shares were asked for.
    fn looks(&self) -> usize {
        self.drive.api.routes().iter().filter(|route| *route == "GET /api/v1/shares/invites/incoming").count()
    }
}

#[tokio::test]
async fn a_change_of_somebody_else_arrives_during_a_long_upload() {
    let pc = Pc::synced().await;
    let before = pc.version();
    pc.drive.owner.push_newer_version(PLAN, b"the words of somebody else\n").unwrap();
    // The upload goes on until the change is here.
    let upload = async {
        for _ in 0..1000 {
            if pc.version() > before {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    };
    assert!(pc.beside.beside_every(NEVER, OFTEN, PullLock::Free, upload).await);
    assert_eq!(pc.beside.state.changed_beside.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn two_looks_at_the_shares_at_once_are_one() {
    let pc = Pc::synced().await;
    let before = pc.looks();
    let a_while = || tokio::time::sleep(Duration::from_millis(500));
    // Another one looks: the tick's refresh, or the look beside another step.
    let other = pc.beside.shares.lock().await;
    pc.beside.beside_every(NEVER, OFTEN, PullLock::Held, a_while()).await;
    assert_eq!(pc.looks(), before);
    drop(other);
    // Another one pulls.
    let pull = pc.beside.state.pull.lock().await;
    pc.beside.beside_every(NEVER, OFTEN, PullLock::Free, a_while()).await;
    assert_eq!(pc.looks(), before);
    drop(pull);
    pc.beside.beside_every(NEVER, OFTEN, PullLock::Free, a_while()).await;
    assert!(pc.looks() > before);
}

#[tokio::test]
async fn a_first_list_that_came_before_the_step_is_told_in_it_once() {
    let pc = Pc::new();
    let (bridge, board) = (&pc.beside.bridge, pc.beside.bridge.transfers());
    board.set_first_list(FirstList::Awaited);
    let step = async {
        assert!(bridge.db().get_file(MINE).unwrap().is_some(), "the list is here before the step");
        assert_eq!(board.first_list(), FirstList::Here);
        assert!(bridge.db().fp_changed_after(0).unwrap().contains(&MINE.to_string()));
        bridge.db().fp_change_tip().unwrap()
    };
    let told = pc.beside.beside_every(NEVER, NEVER, PullLock::Free, step).await;
    // What the tick that follows does with a first list finds nothing left.
    assert!(!first_list_owed(bridge.db()));
    assert_eq!(bridge.db().record_first_listing_changes().unwrap(), 0);
    assert_eq!(bridge.db().fp_change_tip().unwrap(), told);
}
