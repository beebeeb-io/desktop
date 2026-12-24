//! The rig of the send-lane and beside-pull tests: a real bridge on the fake account, behind a gate that can hold,
//! slow down or refuse any request and that writes down when each began and ended.

use super::*;
use crate::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use crate::test_api::{FakeApi, Handler, Reply, Request};
use std::time::Instant;

/// One request as the server saw it: `init <file>`, `chunk <file>`, `complete <file>`, `folder <id>`, `patch <id>`,
/// `trash <id>`, else its route.
#[derive(Debug, Clone)]
pub(super) struct Seen {
    pub(super) what: String,
    pub(super) began: Instant,
    pub(super) ended: Option<Instant>,
}

type Refuse = Box<dyn FnMut(&str) -> Option<Reply> + Send>;

#[derive(Default)]
pub(super) struct Gate {
    held: Mutex<HashSet<String>>,
    log: Mutex<Vec<Seen>>,
    sessions: Mutex<HashMap<String, String>>,
    refuse: Mutex<Option<Refuse>>,
    pub(super) answer_ms: std::sync::atomic::AtomicU64,
    /// Set when the rig goes: no held request outlives its test.
    open: AtomicBool,
}

impl Gate {
    /// Hold every request whose name starts with `what` until [`Self::release`].
    pub(super) fn hold(&self, what: &str) {
        self.held.lock().unwrap().insert(what.to_string());
    }
    pub(super) fn release(&self, what: &str) {
        self.held.lock().unwrap().remove(what);
    }
    /// `refuse` may answer a request in the server's place.
    pub(super) fn refuse(&self, refuse: impl FnMut(&str) -> Option<Reply> + Send + 'static) {
        *self.refuse.lock().unwrap() = Some(Box::new(refuse));
    }
    pub(super) fn seen(&self) -> Vec<Seen> {
        self.log.lock().unwrap().clone()
    }
    pub(super) fn count(&self, what: &str) -> usize {
        self.seen().iter().filter(|seen| seen.what.starts_with(what)).count()
    }
    /// When the first request named exactly `what` began, and ended.
    pub(super) fn first(&self, what: &str) -> Option<Seen> {
        self.seen().into_iter().find(|seen| seen.what == what)
    }

    fn name(&self, req: &Request) -> String {
        let path = req.path.split('?').next().unwrap_or_default().to_string();
        let parts: Vec<&str> = path.trim_start_matches("/api/v1/").split('/').collect();
        let of = |session: &str| self.sessions.lock().unwrap().get(session).cloned().unwrap_or_default();
        let text = |field: &str| req.json()[field].as_str().unwrap_or_default().to_string();
        match (req.method.as_str(), parts.as_slice()) {
            ("POST", ["uploads", "init"]) => format!("init {}", text("file_id")),
            ("PUT", ["uploads", session, "chunks", _]) => format!("chunk {}", of(session)),
            ("POST", ["uploads", session, "complete"]) => format!("complete {}", of(session)),
            ("POST", ["files", "folder"]) => format!("folder {}", text("folder_id")),
            ("PATCH", ["files", id]) => format!("patch {id}"),
            ("DELETE", ["files", id]) => format!("trash {id}"),
            _ => req.route(),
        }
    }

    fn handler(self: &Arc<Self>, inner: Handler) -> Handler {
        let gate = self.clone();
        Arc::new(move |req: &Request| {
            let what = gate.name(req);
            let at = {
                let mut log = gate.log.lock().unwrap();
                log.push(Seen {
                    what: what.clone(),
                    began: Instant::now(),
                    ended: None,
                });
                log.len() - 1
            };
            std::thread::sleep(Duration::from_millis(gate.answer_ms.load(Ordering::SeqCst)));
            while !gate.open.load(Ordering::SeqCst)
                && gate.held.lock().unwrap().iter().any(|held| what.starts_with(held.as_str()))
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            let refused = gate.refuse.lock().unwrap().as_mut().and_then(|refuse| refuse(&what));
            let reply = refused.unwrap_or_else(|| inner(req));
            if what.starts_with("init ") {
                let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap_or_default();
                if let (Some(session), Some(file)) = (body["upload_session_id"].as_str(), body["file_id"].as_str()) {
                    gate.sessions.lock().unwrap().insert(session.into(), file.into());
                }
            }
            gate.log.lock().unwrap()[at].ended = Some(Instant::now());
            reply
        })
    }
}

pub(super) struct Rig {
    pub(super) account: Arc<FakeAccount>,
    pub(super) gate: Arc<Gate>,
    pub(super) bridge: Arc<EngineBridge>,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) root: PathBuf,
    next: std::cell::Cell<i64>,
    // Last: the server joins its threads once the gate is open.
    _api: FakeApi,
    dir: tempfile::TempDir,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.gate.open.store(true, Ordering::SeqCst);
    }
}

pub(super) type Step = tokio::task::JoinHandle<anyhow::Result<TransferLoopOutcome>>;

/// An invented item id.
pub(super) fn id(n: u32) -> String {
    format!("a0940000-0000-4000-8000-{n:012}")
}

pub(super) async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "it did not happen in 20 s: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

impl Rig {
    /// `seed` puts what the account holds already; its first listing is pulled before the rig is handed out.
    pub(super) async fn start(seed: impl FnOnce(&FakeAccount)) -> Self {
        let (account, _) = FakeAccount::register("lanes@example.invalid", "a password", TEST_PHRASE);
        let account = Arc::new(account);
        seed(&account);
        let gate = Arc::new(Gate::default());
        // The fake answers a new folder but does not keep it; an upload into it needs it there.
        let (served, holder) = (account_handler(account.clone()), account.clone());
        let keeps_folders: Handler = Arc::new(move |req: &Request| {
            let reply = served(req);
            if req.route() == "POST /api/v1/files/folder" && reply.status == 200 {
                let body = req.json();
                if let Some(folder) = body["folder_id"].as_str() {
                    holder.add_item(folder, body["parent_id"].as_str(), folder, true, 0);
                }
            }
            reply
        });
        let api = FakeApi::start(gate.handler(keeps_folders));
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Beebeeb");
        std::fs::create_dir_all(&root).unwrap();
        let client = ApiClient::new(api.base.clone(), account.session_token.clone(), account.master_key)
            .with_rate_limits(Duration::from_millis(400), Duration::from_millis(800));
        let stop = Arc::new(AtomicBool::new(false));
        let bridge = Arc::new(EngineBridge::new_with_stop_flag(
            &crate::identity::TEST,
            Arc::new(StateDb::open(dir.path().join("state.db")).unwrap()),
            Arc::new(client),
            stop.clone(),
        ));
        let pulled = sync_tick_outcome(&bridge, &root).await.unwrap();
        assert!(pulled.reached_server);
        Self {
            account,
            gate,
            bridge,
            stop,
            root,
            next: std::cell::Cell::new(1),
            _api: api,
            dir,
        }
    }

    pub(super) fn db(&self) -> &StateDb {
        self.bridge.db()
    }

    /// Queue one change, after every change queued before it. Its op id is returned.
    pub(super) fn queue(&self, change: impl FnOnce(&mut PendingOperation)) -> String {
        let n = self.next.replace(self.next.get() + 1);
        let mut op = PendingOperation {
            op_id: format!("op-{n:04}"),
            kind: OperationKind::UploadVersion,
            file_id: None,
            parent_id: None,
            target_path: None,
            metadata_json: None,
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 5,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at: n,
            updated_at: n,
        };
        change(&mut op);
        self.db().enqueue_operation(&op).unwrap();
        op.op_id
    }

    fn upload(&self, file: &str, parent: Option<&str>, bytes: &[u8], operation: &str) -> String {
        let staged = self.dir.path().join(format!("staged-{}", self.next.get()));
        std::fs::write(&staged, bytes).unwrap();
        let name = format!("{file}.txt");
        let metadata = serde_json::json!({
            "operation": operation,
            "content_type": "application/octet-stream",
            "display_name": name,
            "name_encrypted": self.account.encrypted_name(file, &name),
        });
        self.queue(|op| {
            op.file_id = Some(file.to_string());
            op.parent_id = parent.map(str::to_string);
            op.target_path = Some(name);
            op.payload_path = Some(staged.to_string_lossy().into_owned());
            op.metadata_json = Some(metadata.to_string());
        })
    }
    /// A new file.
    pub(super) fn create(&self, file: &str, parent: Option<&str>, bytes: &[u8]) -> String {
        self.upload(file, parent, bytes, "create_file")
    }
    /// A save of a file the server has, made from the version this PC lists.
    pub(super) fn save(&self, file: &str, bytes: &[u8]) -> String {
        let base = self.db().get_file_contract_state(file).unwrap().map(|row| row.current_version);
        let op_id = self.upload(file, None, bytes, "upload_version");
        self.db()
            .hold_lock_for_test()
            .execute(
                "UPDATE operation_queue SET base_version = ?2 WHERE op_id = ?1",
                rusqlite::params![op_id, base],
            )
            .unwrap();
        op_id
    }
    pub(super) fn create_folder(&self, folder: &str, parent: Option<&str>) -> String {
        let name = self.account.encrypted_name(folder, folder);
        self.queue(|op| {
            op.kind = OperationKind::CreateFolder;
            op.file_id = Some(folder.to_string());
            op.parent_id = parent.map(str::to_string);
            op.metadata_json = Some(serde_json::json!({ "name_encrypted": name }).to_string());
        })
    }
    pub(super) fn trash(&self, item: &str) -> String {
        self.queue(|op| {
            op.kind = OperationKind::TrashFile;
            op.file_id = Some(item.to_string());
        })
    }
    pub(super) fn move_out(&self, item: &str, from: &str) -> String {
        self.queue(|op| {
            op.kind = OperationKind::MoveFile;
            op.file_id = Some(item.to_string());
            op.metadata_json = Some(serde_json::json!({ "vacated_parent_id": from }).to_string());
        })
    }

    /// The tick's own step, on a task (so it is also shown that a step can run on one).
    pub(super) fn step(&self) -> Step {
        let (bridge, root) = (self.bridge.clone(), self.root.clone());
        tokio::spawn(async move { bridge.process_due_operations(&root, now_secs()).await })
    }
    pub(super) fn queued(&self, op_id: &str) -> Option<PendingOperation> {
        self.db().get_operation(op_id).unwrap()
    }
    pub(super) fn status(&self, file: &str) -> Option<FileStatus> {
        self.db().get_file(file).unwrap().map(|row| row.status)
    }
}
