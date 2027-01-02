//! `lifecycle` — the `EngineBridge` impl for construction, accessors, the pass loop and its operation dispatch, split out of `engine_bridge.rs`.

use super::*;
use super::send_lanes::{SendQueue, Start, StepTurn, is_backup_op};

impl EngineBridge {
    /// Build a bridge with its own private, never-flipped stop flag. Correct
    /// for the one-shot bridges Tauri IPC commands build over the app-local
    /// state DB (restore version, set pin, resolve conflict, …) — those are
    /// each a fresh, independent unit of work, not the long-running engine
    /// loop `EngineRunner` owns, so there is nothing external that should
    /// ever ask THIS instance to stop mid-call.
    pub fn new(identity: &'static crate::identity::EngineIdentity, db: Arc<StateDb>, api: Arc<ApiClient>) -> Self {
        Self {
            is_the_engines: false,
            ..Self::new_with_stop_flag(identity, db, api, Arc::new(AtomicBool::new(false)))
        }
    }

    /// Like [`Self::new`], but shares an externally-owned stop flag —
    /// [`crate::runner`]'s `run` passes the SAME `Arc<AtomicBool>` its
    /// `EngineRunner` flips on `abort()`, so this bridge (and every clone of
    /// it handed to the IPC socket server / Windows upload watcher) observes
    /// the stop request the instant it's set, not just at the next tick
    /// boundary.
    pub fn new_with_stop_flag(
        identity: &'static crate::identity::EngineIdentity,
        db: Arc<StateDb>,
        api: Arc<ApiClient>,
        stopping: Arc<AtomicBool>,
    ) -> Self {
        Self {
            identity,
            db,
            api,
            wire: WireCounters::new(),
            transfers: crate::transfer_progress::TransferBoard::new(),
            stopping,
            is_the_engines: true,
            thumbnails_pending: std::sync::Mutex::new(HashSet::new()),
            request_rows: std::sync::Mutex::new(HashSet::new()),
            request_keys: std::sync::Mutex::new(None),
            keys_of_pass: std::sync::Mutex::default(),
            looked_through: std::sync::Mutex::default(),
            member_keys: std::sync::Mutex::default(),
            failed_snapshots: std::sync::atomic::AtomicU32::new(0),
            not_placed: std::sync::Mutex::default(),
            newly_held: Default::default(),
            refusal_brake: Default::default(),
            renamed_here: Default::default(),
            without_entry: Default::default(),
            gone_from_old_place: Default::default(),
            left_behind: Default::default(),
            resume: crate::runner::ResumeTicket::default(),
            session: None,
            paused: Arc::new(AtomicBool::new(false)),
            backup_api: std::sync::OnceLock::new(),
            chain_after: crate::write_token::ChainAfter::Any,
            applied_ahead: Default::default(),
            superseded: Default::default(),
            trash_hold: Default::default(),
            plain_folders: Default::default(),
            #[cfg(any(test, feature = "test-support"))]
            seams: Seams::default(),
        }
    }

    /// L12: remember (or forget) that `id` is a request row, so a download takes
    /// the sealed request key instead of a derived one.
    pub fn set_request_row(&self, id: &str, request: bool) {
        let mut rows = self
            .request_rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if request {
            rows.insert(id.to_string());
        } else {
            rows.remove(id);
        }
    }

    pub fn is_request_row(&self, id: &str) -> bool {
        self.request_rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(id)
            // P3-3: the fact is persisted on the record, so a fresh process (or
            // a row listed before this pass) still reads the seal as `C`.
            || self
                .db
                .get_owned_key_record(id)
                .ok()
                .flatten()
                .is_some_and(|record| record.request_row)
    }

    pub(crate) fn owner_key_scope(&self) -> crate::owner_keys::AccountScope<'_> {
        crate::owner_keys::AccountScope::new(&self.db, &self.api, &self.stopping)
    }

    /// Mark or clear `file_id`'s landed write as waiting for its new thumbnails (spec §5.6).
    pub(super) fn set_thumbnails_pending(&self, file_id: &str, wait: ThumbnailWait) {
        let mut set = self
            .thumbnails_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if wait.is_waiting() {
            set.insert(file_id.to_string());
        } else {
            set.remove(file_id);
        }
    }

    /// Whether `file_id`'s landed write still waits for its new thumbnails (spec §5.6).
    #[cfg_attr(not(any(unix, any(test, feature = "test-support"))), allow(dead_code))]
    pub(super) fn thumbnails_pending(&self, file_id: &str) -> bool {
        self.thumbnails_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(file_id)
    }

    /// A named point for the concurrency tests; nothing outside tests.
    pub(super) fn seam(&self, name: &'static str) {
        #[cfg(any(test, feature = "test-support"))]
        self.seams.fire(name);
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = name;
    }

    /// Where this bridge stages a Finder write's plaintext copy ([`default_finder_staging_root`]). A test may
    /// point one bridge at bases of its own.
    pub(super) fn finder_staging_root(&self) -> Result<PathBuf, FinderStagingUnavailable> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(bases) = self.seams.staging_bases() {
            return finder_staging_root_from(&bases);
        }
        default_finder_staging_root(self.identity)
    }

    /// Report transfer progress to `board` (task 1683 slice 2).
    pub fn with_transfers(mut self, board: Arc<crate::transfer_progress::TransferBoard>) -> Self {
        // LD-0105 U1: a new engine (a sign-in, an unlock, an account switch) never shows the failed
        // rows, with their file names, that an earlier engine left on the shared board.
        board.forget_failed();
        self.transfers = board;
        self
    }

    /// Queue a content modify only after the queued write `chain` allows (review of desktop#432, delta 3): the
    /// viewer's save follows its own opening's latest queued save alone. Any other is refused, nothing queued
    /// ([`BehindAnotherWrite`]).
    pub(crate) fn with_chain_after(mut self, chain: crate::write_token::ChainAfter) -> Self {
        self.chain_after = chain;
        self
    }

    /// The content write this bridge queues next replaces these saves of `file_id`, the window's own
    /// ([`crate::state_db::Superseded`]); for a copy made next to the file, `file_id` is the original.
    pub(crate) fn with_superseded(mut self, file_id: &str, op_ids: Vec<String>) -> Self {
        self.superseded = (file_id.to_string(), op_ids);
        self
    }

    /// What [`Self::with_superseded`] named, as the accept takes it.
    pub(super) fn superseded(&self) -> crate::state_db::Superseded<'_> {
        crate::state_db::Superseded {
            file_id: &self.superseded.0,
            op_ids: &self.superseded.1,
        }
    }

    /// Unlink the staged copies an accept released (they are already marked in the journal).
    pub(super) fn unlink_released(&self, released: &[String]) {
        for path in released {
            crate::staged_payload::remove_or_log(&self.db, std::path::Path::new(path));
        }
    }

    /// Share the account's resume and pass requests (spec D11; review P2). [`crate::runner`]'s `run` passes the same
    /// ticket it serves in [`Self::reconcile_then_resume`].
    pub fn with_resume(mut self, resume: crate::runner::ResumeTicket) -> Self {
        if resume.session.is_some() {
            self.session = resume.session;
        }
        self.resume = resume;
        self
    }

    /// The sign-in this bridge's work belongs to (`AccountRuntime::sign_in`): the engine's own moves of an ended share's
    /// changes to the own top level are remembered for it (`share_home::went_home`).
    pub fn with_session(mut self, session: crate::account::SessionGeneration) -> Self {
        self.session = Some(session);
        self
    }

    /// Share the runner's pause: what is in flight finishes, and nothing more is started while it is set.
    pub fn with_pause(mut self, paused: Arc<AtomicBool>) -> Self {
        self.paused = paused;
        self
    }

    /// Review P2 (task 1888): a release asked for a pass that no committed pass has served yet. A released change may
    /// be a ghost folder's create the pass has not seen; sent now, it would make a folder the server already has a
    /// second time (anti-goal 1). The next successful tick runs the pass.
    ///
    /// While one is owed only a save of a file the server has is started. Never on a Mac: its queue does not wait for
    /// the pass.
    fn a_pass_is_owed(&self) -> bool {
        cfg!(not(target_os = "macos"))
            && self.resume.pass_wanted.load(Ordering::SeqCst) > self.resume.pass_served.load(Ordering::SeqCst)
    }

    /// The transfer board: the first listing (syncflow), tests, and a Windows range session's Activity row (LD-0105 W2).
    pub fn transfers(&self) -> &Arc<crate::transfer_progress::TransferBoard> {
        &self.transfers
    }

    /// Remember that a transfer finished, for the popover's recent-activity arrow.
    /// Best-effort: a failed write costs a row in a list, never the transfer.
    pub(super) fn record_transfer_done(
        &self,
        direction: crate::transfer_progress::Direction,
        file_id: &str,
        bytes: u64,
    ) {
        let (name, rel_path) = match self.db.get_file(file_id) {
            Ok(Some(entry)) => (crate::transfer_progress::display_name(&entry.path), Some(entry.path)),
            _ => return,
        };
        let input = crate::state_db::TransferActivityInput {
            direction: direction.as_str(),
            file_id: Some(file_id.to_string()),
            file_name: name,
            rel_path,
            bytes: i64::try_from(bytes).unwrap_or(i64::MAX),
            occurred_at: now_secs(),
        };
        if let Err(e) = self.db.record_transfer_activity(input) {
            tracing::debug!(error = %e, "could not record transfer activity (best-effort)");
        }
    }

    /// `true` once a caller has asked this engine to stop (task 1538).
    /// `SeqCst` — this flag is the FIRST thing `EngineRunner::abort` sets,
    /// before it even sends the tick loop's cancel oneshot, specifically so
    /// this read is guaranteed to observe it promptly from any thread.
    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Borrow the underlying state DB so callers (e.g. [`sync_tick`])
    /// can do their own writes without piping every operation through
    /// the bridge.
    pub fn db(&self) -> &StateDb {
        &self.db
    }

    /// The database for work that outlives one call: a range session's identity recorder, a read on the blocking pool.
    pub fn db_arc(&self) -> Arc<StateDb> {
        self.db.clone()
    }

    /// Borrow the API client for the same reason.
    pub fn api(&self) -> &ApiClient {
        &self.api
    }

    /// Spec D11, D12 and I6 (task 1888): Windows and Linux resume the operations paused for `auth` here, in the engine,
    /// after a successful pull proved that the server accepts this session's token. It acts at the run's first
    /// successful tick (`*reconciled` still false; the first-tick rule) and at any later one where a sign-in asked
    /// (`asked > done`). Each time:
    /// - the reconcile pass (D1-D10), then the removal of the scaffolding directories it dropped (D5);
    /// - the key check (D12): every name that can be checked opens under this session's key, or every `auth` op is held
    ///   as `key_replaced`;
    /// - the resume (or that hold), then `done = asked`.
    ///
    /// A release that asked for a pass (`pass_wanted > pass_served`; review P2) gets the pass alone: no key check, no
    /// resume. Any committed pass serves the release ask it read before it planned.
    ///
    /// `*reconciled` turns true only when all of it committed, so a step that fails is tried again at the next tick,
    /// and nothing is resumed before a pass of this run (I6). Local only, counts only in the log (I7).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub async fn reconcile_then_resume(
        &self,
        sync_root: &Path,
        resume: &crate::runner::ResumeTicket,
        reconciled: &mut bool,
    ) -> anyhow::Result<()> {
        let asked = resume.asked.load(Ordering::SeqCst);
        // Review P2: a release's ask, read before the pass plans, so the pass that serves it has seen the release.
        let wanted = resume.pass_wanted.load(Ordering::SeqCst);
        let first_pass = !*reconciled;
        let resume_owed = first_pass || asked > resume.done.load(Ordering::SeqCst);
        if !resume_owed && wanted <= resume.pass_served.load(Ordering::SeqCst) {
            return Ok(());
        }
        let opts = crate::held_queue::Options {
            device_segment: crate::runner::device_name()
                .map(|name| crate::known_folder::sanitize_device_segment(&name)),
            case_insensitive: cfg!(windows),
        };
        let now = now_secs();
        let counts = self.db.reconcile_held_queue(&opts, now, &|rel| {
            crate::stored_path::path_under(sync_root, rel)
                .is_some_and(|dir| crate::state_db::tree_holds_a_file(&dir))
        })?;
        remove_scaffold_dirs(sync_root, &counts.scaffold_dirs);
        tracing::info!(
            landed = counts.landed,
            remapped = counts.remapped,
            replay = counts.replay,
            held = counts.held_ambiguous
                + counts.held_acts_on_ghost
                + counts.held_parents_disagree
                + counts.held_twin_busy,
            released = counts.released,
            rearmed = counts.rearmed + counts.rearmed_paused,
            parent_resolved = counts.parent_resolved,
            scaffold_dropped = counts.scaffold_dropped,
            backup_unknown_kept = counts.backup_unknown_kept,
            file_twin = counts.file_twin,
            "reconcile pass committed"
        );
        // A pass that only a release asked for resumes nothing: a release is not a sign-in (spec D11).
        let (resumed, held_key_replaced) = if !resume_owed {
            (0, 0)
        } else if self.auth_ops_open_under_this_key()? {
            (self.db.resume_operations_paused_for_auth(now)?, 0)
        } else {
            (0, self.db.hold_operations_paused_for_auth_as_key_replaced(now)?)
        };
        if resume_owed {
            resume.done.fetch_max(asked, Ordering::SeqCst);
            // dc-136d: a sign-in or an unlock put a key in memory (also a rotated one, which reaches this PC only
            // this way): the names no earlier key opened are tried again. Best effort: a failure keeps the marks.
            // mac-250: only when the key is not the one the marks were last tried under; asking at every launch made a
            // whole-tree re-snapshot at every launch for names no key opens.
            let key_tag = crate::state_db::unlock_key_tag(self.api.master_key());
            if let Err(error) = self.db.retry_unreadable_names_for_key(&key_tag) {
                tracing::warn!(%error, "could not ask to read the unreadable names again after the unlock");
            }
        }
        resume.pass_served.fetch_max(wanted, Ordering::SeqCst);
        *reconciled = true;
        tracing::info!(
            resumed,
            held_key_replaced,
            first_pass,
            "after the reconcile pass: the operations paused for auth were resumed, or held under a replaced key"
        );
        Ok(())
    }

    /// Spec D12 (task 1888): whether the operations paused for `auth` were queued under this session's vault key. An op
    /// is checked when its metadata carries a sealed name (an envelope, as the 2267 proof reads it) and no shared
    /// context (`shared_root_id`, `share_id`), so its name is sealed by its own `file_id`: it must open under the
    /// master key in memory ([`name_opens`]). Ops with no name, or with a shared context, are not checked and follow
    /// the verdict; with none checked, nothing contradicts this key and the verdict is that they open. The key never
    /// leaves memory, and nothing is logged.
    fn auth_ops_open_under_this_key(&self) -> Result<bool, EngineError> {
        let master_key = self.api.master_key();
        for op in self.db.operations_paused_for_auth()? {
            if super::release_refused::queued_name_opens(master_key, &op) == Some(false) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub async fn process_due_operations(&self, sync_root: &Path, now: i64) -> anyhow::Result<TransferLoopOutcome> {
        self.process_due(sync_root, now, StepScope::Everything).await
    }

    /// w36: [`Self::process_due_operations`] without the backup's uploads: the step a save's nudge gets while a tick
    /// runs. While another whole step runs it only asks that one to look at the queue again ([`StepTurn`]).
    pub async fn process_due_changes(&self, sync_root: &Path, now: i64) -> anyhow::Result<TransferLoopOutcome> {
        self.process_due(sync_root, now, StepScope::Changes).await
    }

    /// The due changes of `file_id` alone, beside any other step: a save the viewer sends itself. An item another step
    /// is sending is left to that step ([`Self::begin_item`]).
    pub async fn process_due_file(
        &self,
        sync_root: &Path,
        now: i64,
        file_id: &str,
    ) -> anyhow::Result<TransferLoopOutcome> {
        self.process_due(sync_root, now, StepScope::File(file_id)).await
    }

    /// w36: `op_id` is this step's to send until the guard drops, or `None`: another step is sending it.
    pub(super) fn begin_op(&self, op_id: &str) -> Option<InFlight> {
        InFlight::begin(format!("op\u{0}{}\u{0}{op_id}", self.queue_key()))
    }

    /// `file_id` is this step's until the guard drops, or `None`: another step is sending a change of the same item, and
    /// two changes of one item are never sent at once.
    pub(super) fn begin_item(&self, file_id: &str) -> Option<InFlight> {
        InFlight::begin(format!("item\u{0}{}\u{0}{file_id}", self.queue_key()))
    }

    /// Which queue this bridge sends: two engines (tests) can hold the same ids. An in-memory database has no file.
    fn queue_key(&self) -> String {
        let key = self.db.file_key();
        if key.is_empty() {
            format!("{:p}", Arc::as_ptr(&self.db))
        } else {
            key
        }
    }

    /// The due work of one step: listed for its scope, in the queue's order.
    fn list_due(&self, scope: StepScope<'_>, at: i64) -> anyhow::Result<Vec<PendingOperation>> {
        let mut due = self.db.list_due_operations(at.saturating_add(super::line_waits::look_ahead_secs()))?;
        due.retain(|op| scope.takes(op) && super::line_waits::is_due(op, at));
        // A Mac's list has no parent gate (`DUE_PARENT_GATE_SQL`), and the folder's create is not in the list of one
        // file: a change in a folder that is not made yet, and every later change of that file, is left to the runner's
        // step, which makes the folder first.
        if cfg!(target_os = "macos") && matches!(scope, StepScope::File(_)) {
            for at in 0..due.len() {
                if let Some(folder) = due[at].parent_id.as_deref()
                    && self.db.has_queued_create_for(folder, None)?
                {
                    due.truncate(at);
                    break;
                }
            }
        }
        Ok(due)
    }

    /// A save of `file_id` was refused because the file moved on. The pull passes over a file with a queued write, so
    /// the version that refused it is asked for here: the person's choices need it. `false`: the server gave no answer.
    async fn learn_refusing_version(&self, file_id: &str) -> bool {
        let Ok(meta) = self.api.get_file(file_id).await else {
            return false;
        };
        if let Some(version) = meta["download_version"]["version_number"].as_i64() {
            let size = meta["size_bytes"].as_i64().unwrap_or(0);
            match self.db.apply_snapshot_version(file_id, version, size, false) {
                // Finder shows the new state with the next signal.
                #[cfg(target_os = "macos")]
                Ok(crate::state_db::SnapshotVersion::Raised { .. }) => {
                    crate::runner::owe_working_set_signal(&[file_id.to_string()]);
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "a refused save: the newer version could not be recorded"),
            }
        }
        true
    }

    /// [`Self::learn_refusing_version`] for the refused saves still without it: parked by an earlier build, or the
    /// request failed. Stops when the server does not answer a few times.
    pub(crate) async fn learn_refusing_versions(&self) {
        let files = match self.db.refused_saves_without_newer_version() {
            Ok(files) => files,
            Err(error) => {
                tracing::warn!(%error, "a refused save: the list could not be read");
                return;
            }
        };
        let mut unanswered = 0;
        for file_id in files {
            if self.is_stopping() || unanswered == 3 {
                return;
            }
            if !self.learn_refusing_version(&file_id).await {
                unanswered += 1;
            }
        }
    }

    /// One queue step: sends the due changes, several at once ([`SendQueue`] decides which), until nothing is left that
    /// it could send. It looks at the queue again while it runs, so a save, or files added while a large one goes up,
    /// do not wait for the next step.
    async fn process_due(
        &self,
        sync_root: &Path,
        now: i64,
        mut scope: StepScope<'_>,
    ) -> anyhow::Result<TransferLoopOutcome> {
        use futures_util::StreamExt;
        let mut outcome = TransferLoopOutcome::default();
        #[cfg(target_os = "windows")]
        if !self.is_stopping() {
            crate::windows_cf::upload_finalization::retry(&self.db, sync_root);
        }
        let mut turn = match scope {
            StepScope::File(_) => None,
            StepScope::Everything | StepScope::Changes => match StepTurn::take(self.queue_key(), matches!(scope, StepScope::Everything)) {
                Some(turn) => Some(turn),
                None => return Ok(outcome),
            },
        };
        let _keys_of_pass = self.keep_share_keys();
        // Windows does this after its pull, with the rest of its repair.
        if cfg!(any(target_os = "macos", test)) && !matches!(scope, StepScope::File(_)) {
            self.send_on_in_restored_folders(now);
        }
        // 0.9.4: since when this step lets changes that were never sent past a brake that is on.
        let mut asking_since: Option<std::time::Instant> = None;
        let clock = StepClock::new(now);
        let limited = crate::config::DesktopConfig::load_for(self.identity).is_ok_and(|c| c.upload_kbps_limit > 0);
        let mut queue = SendQueue::new(limited);
        // The ids are read before the list: a change queued between the two is in the list, and in the first look.
        let mut known = match scope {
            StepScope::File(_) => HashSet::new(),
            StepScope::Everything | StepScope::Changes => self.db.operation_ids()?,
        };
        let mut listed_at = tokio::time::Instant::now();
        queue.replace(&self.db, self.list_due(scope, now)?)?;
        let mut list_cost = listed_at.elapsed();
        let mut looked_at = listed_at;

        let mut lanes = futures_util::stream::FuturesUnordered::new();
        // Something landed or was asked for that can make more due: list again when nothing listed can start.
        let mut list_again = false;
        // Something may stand in the queue before what this step would add (a trash it left to the list, a change whose
        // outcome could not be written): nothing is added until the whole list, which has the order, is read.
        let mut whole_list_owed = false;
        // Ops that moved under their attempt, and when: this step leaves them alone for a while.
        let mut moved: HashMap<String, tokio::time::Instant> = HashMap::new();
        // Nothing more is started until then: the account was refused for a while, or the queue could not be read or
        // written. A step that a large file keeps open for hours goes on after it, as the next tick would.
        let mut closed_until: Option<tokio::time::Instant> = None;
        let mut failed: Option<anyhow::Error> = None;
        let mut stopping_since: Option<tokio::time::Instant> = None;
        loop {
            if !lanes.is_empty() && closed_until.is_some_and(|until| tokio::time::Instant::now() >= until) {
                closed_until = None;
                // Not from the old list: a change that went wrong is off it, and one behind it would pass it.
                queue.drop_waiting();
                whole_list_owed = true;
                list_again = true;
                if let Some(error) = failed.take() {
                    tracing::warn!(%error, "a queue step could not read or write the queue; it goes on");
                }
            }
            while closed_until.is_none() && !self.is_stopping() && !self.paused.load(Ordering::Relaxed) {
                let started = queue.start_next(&self.db, self.a_pass_is_owed(), &mut |op| {
                    self.start_op(op, sync_root, &clock, &mut outcome, &mut asking_since)
                });
                match started {
                    Ok(Some(job)) => lanes.push(self.send_one(job, sync_root, &clock)),
                    Ok(None) => break,
                    Err(error) => {
                        closed_until = Some(tokio::time::Instant::now() + LIST_AGAIN_FOR_RETRIES);
                        failed.get_or_insert(error);
                    }
                }
            }
            let may_list = closed_until.is_none()
                && !self.is_stopping()
                && !self.a_pass_is_owed()
                && !self.paused.load(Ordering::Relaxed);
            let mut look = false;
            if lanes.is_empty() {
                if !may_list {
                    break;
                }
                if !list_again {
                    // Nothing in flight, nothing that can start and nothing new: the step is over.
                    if turn.as_mut().is_none_or(StepTurn::end) {
                        break;
                    }
                    list_again = true;
                }
            } else {
                tokio::select! {
                    biased;
                    Some(sent) = lanes.next() => {
                        let SentOp { op_id, outcome: one, settled } = sent;
                        queue.finished(&op_id);
                        if one.refused_for_now {
                            closed_until = Some(tokio::time::Instant::now() + LIST_AGAIN_FOR_RETRIES);
                        }
                        outcome.absorb(one);
                        match settled {
                            Ok(Settled::FolderLanded | Settled::UploadLanded) => list_again = true,
                            Ok(Settled::Recorded) => {}
                            Ok(Settled::Moved) => {
                                moved.insert(op_id, tokio::time::Instant::now());
                            }
                            Err(error) => {
                                closed_until = Some(tokio::time::Instant::now() + LIST_AGAIN_FOR_RETRIES);
                                failed.get_or_insert(error);
                            }
                        }
                    }
                    () = tokio::time::sleep(STEP_POLL) => {}
                }
                if self.is_stopping() {
                    // A stop (sign-out, lock, quit) waits 3 s for the whole engine: what is about to be answered gets
                    // a moment to be recorded, and what is not is dropped here, with the bridge it borrows.
                    let since = *stopping_since.get_or_insert_with(tokio::time::Instant::now);
                    if since.elapsed() >= STOP_GRACE {
                        break;
                    }
                    continue;
                }
                look = may_list && looked_at.elapsed() >= LOOK_EVERY;
            }
            if look {
                looked_at = tokio::time::Instant::now();
                list_again |= turn.as_ref().is_some_and(StepTurn::asked_again);
                if turn.is_some() {
                    // What was queued since: read from the newest row back to one this step knows.
                    let read = self
                        .db
                        .operations_queued_since(&known)
                        .map_err(anyhow::Error::from)
                        .and_then(|mut new| {
                            known.extend(new.iter().map(|op| op.op_id.clone()));
                            new.retain(|op| {
                                scope.takes(op) && op.next_retry_at <= clock.present() && op.attempts < op.max_attempts
                            });
                            // A trash goes after the changes queued before it. This step may have dropped one of those
                            // as not due yet, and only the whole list has it in front of the trash. What was queued
                            // after the trash waits for that list too, or it would pass the trash.
                            if whole_list_owed {
                                new.clear();
                            } else if let Some(at) = new.iter().position(|op| op.kind == OperationKind::TrashFile) {
                                new.truncate(at);
                                whole_list_owed = true;
                            }
                            Ok(queue.append(&self.db, new)?)
                        });
                    // What is in flight is still answered and recorded; nothing more is started for a while.
                    if let Err(error) = read {
                        closed_until = Some(tokio::time::Instant::now() + LIST_AGAIN_FOR_RETRIES);
                        failed.get_or_insert(error);
                        continue;
                    }
                }
                // A change that failed in this step waits out its backoff; a step that a large file keeps open for
                // hours takes it again when it is due.
                list_again |= whole_list_owed;
                list_again |= queue.has_room() && listed_at.elapsed() >= LIST_AGAIN_FOR_RETRIES;
            }
            // The tick's own step was turned away by this one: the backup's uploads it would have sent are this step's
            // now.
            if turn.as_ref().is_some_and(StepTurn::backups_asked) {
                scope = StepScope::Everything;
                list_again = true;
            }
            // A list of a long queue is not free: at most a twentieth of the step's time goes to reading it.
            let spaced = listed_at.elapsed() >= LOOK_EVERY.max(list_cost * 20);
            if may_list && list_again && (lanes.is_empty() || (spaced && (whole_list_owed || queue.has_room()))) {
                list_again = false;
                listed_at = tokio::time::Instant::now();
                let read = self.list_due(scope, clock.present()).and_then(|mut due| {
                    due.retain(|op| moved.get(&op.op_id).is_none_or(|at| at.elapsed() >= LIST_AGAIN_FOR_RETRIES));
                    Ok(queue.replace(&self.db, due)?)
                });
                match read {
                    Ok(()) => whole_list_owed = false,
                    Err(error) => {
                        closed_until = Some(tokio::time::Instant::now() + LIST_AGAIN_FOR_RETRIES);
                        failed.get_or_insert(error);
                    }
                }
                list_cost = listed_at.elapsed();
            }
        }
        match failed {
            Some(error)
                if outcome.completed_op_ids.is_empty()
                    && outcome.retried_op_ids.is_empty()
                    && outcome.paused_op_ids.is_empty()
                    && outcome.invalidated_item_ids.is_empty() =>
            {
                Err(error)
            }
            // What did land, park or pause is told all the same; the rest is asked again by the next step.
            Some(error) => {
                tracing::warn!(%error, "operation queue processing failed");
                Ok(outcome)
            }
            None => Ok(outcome),
        }
    }

    /// Take one due change for this step: the two guards, the row as it is now, and its claim.
    fn start_op(
        &self,
        op: &mut PendingOperation,
        sync_root: &Path,
        clock: &StepClock,
        outcome: &mut TransferLoopOutcome,
        asking_since: &mut Option<std::time::Instant>,
    ) -> anyhow::Result<Start<ClaimedJob>> {
        // 0.9.4: the account refused one upload after another: those that failed before ask again in a moment. One
        // that was never sent asks once, so a small change that still fits is not held behind the others; for a while
        // per step, as the next pull and the trash that makes room wait for the step. The rest ask in the next ones.
        if self.refusal_brake.holds(&op.kind)
            && (op.attempts > 0
                || asking_since
                    .get_or_insert_with(std::time::Instant::now)
                    .elapsed()
                    > retry_rule::ASKING_PER_STEP)
        {
            return Ok(Start::Skip);
        }
        // w36: another step is sending this op; that attempt records its outcome.
        let Some(op_guard) = self.begin_op(&op.op_id) else {
            return Ok(Start::Skip);
        };
        // Read again under the guard: the list may be minutes old, and another step may have sent this op since and
        // recorded a failure. Its backoff holds here too.
        match self.db.get_operation(&op.op_id)? {
            Some(fresh) if super::line_waits::is_due(&fresh, clock.present()) => *op = fresh,
            _ => return Ok(Start::Skip),
        }
        // 0.9.4: a delete in the app counts its wait again once its entries are gone, perhaps after this list was
        // read. Asked under the guard above, which is held until that time is set.
        if op.kind == OperationKind::TrashFile
            && let Some(trash) = self.db.get_operation(&op.op_id)?
            && !super::line_waits::is_due(&trash, clock.present())
        {
            return Ok(Start::Skip);
        }
        let item_guard = match op.file_id.as_deref() {
            Some(file_id) => match self.begin_item(file_id) {
                Some(guard) => Some(guard),
                None => return Ok(Start::Busy),
            },
            None => None,
        };
        // 0.9.10: something is at the place of this delete again: a scan looks at it first. The op stays as it is, and no try
        // is counted; the next step asks again.
        if op.kind == OperationKind::TrashFile && self.trash_waits_for_a_look(sync_root, op)? {
            return Ok(Start::Skip);
        }
        // The list is read once per pass, and an upload that lands moves
        // the later ops of its file along (`StateDb::apply_landing`),
        // so run each op as it is NOW: the claim re-reads it, enforces its
        // file's content order and marks this attempt, in one transaction.
        // Every write that records the attempt's outcome names the claim.
        // Every outcome that changes how an item is presented (spec §9.1) puts the
        // item's id in `invalidated_item_ids`, once its transaction committed, so the tick's
        // one working-set signal tells the system to read it again. Without it a park
        // reached Finder only at the next unrelated signal, and the person could keep
        // editing a file whose saves would not upload.
        self.seam("claim:before_tx");
        let claimed = match self.db.claim_operation(&op.op_id, clock.now())? {
            // Waiting for an earlier content op of its file is not an attempt.
            ClaimOutcome::Gone => return Ok(Start::Skip),
            ClaimOutcome::Wait => {
                self.trash_goes_without_a_key(op, sync_root)?;
                return Ok(Start::Skip);
            }
            // The rows are gone: Finder is told with the tick's signal.
            ClaimOutcome::Dropped(released) => {
                self.unlink_released(&released);
                outcome.invalidated_item_ids.extend(op.file_id.clone());
                outcome.dropped = true;
                return Ok(Start::Skip);
            }
            // The hand-over committed (spec §8.4); the successor itself still waits.
            ClaimOutcome::WaitAfterHandOver(took_over) => {
                self.after_hand_over(op, &took_over);
                outcome.invalidated_item_ids.extend(op.file_id.clone());
                return Ok(Start::Skip);
            }
            ClaimOutcome::Claimed(claimed) => {
                if let Some(took_over) = &claimed.took_over {
                    self.after_hand_over(&claimed.op, took_over);
                    outcome.invalidated_item_ids.extend(claimed.op.file_id.clone());
                }
                *claimed
            }
            // The park committed in the claim's transaction, with any hand-over: the
            // successor is the op that parked, so its id covers both.
            ClaimOutcome::Parked {
                op_id,
                file_id,
                reason,
                took_over,
            } => {
                if let Some(took_over) = &took_over {
                    self.after_hand_over(op, took_over);
                }
                log_parked(&op_id, file_id.as_deref(), reason);
                outcome.invalidated_item_ids.extend(file_id);
                outcome.retried_op_ids.push(op_id);
                return Ok(Start::Skip);
            }
        };
        Ok(Start::Go(ClaimedJob {
            claimed,
            _guards: (op_guard, item_guard),
        }))
    }

    /// One lane's work: send the claimed change and record what became of it. The guards go after the record.
    async fn send_one(&self, job: ClaimedJob, sync_root: &Path, clock: &StepClock) -> SentOp {
        let ClaimedJob { claimed, _guards } = job;
        let op_id = claimed.op.op_id.clone();
        let mut outcome = TransferLoopOutcome::default();
        let result = self
            .execute_operation(&claimed, sync_root, clock.now(), &mut outcome.post_complete_errors)
            .await
            .map_err(land_error_to_anyhow);
        let settled = self.settle(claimed, result, sync_root, clock.now(), &mut outcome).await;
        SentOp {
            op_id,
            outcome,
            settled,
        }
    }

    /// Record what became of one attempt (`result`) in the queue, and in `outcome`. Every write names the claim.
    async fn settle(
        &self,
        claimed: ClaimedOp,
        result: anyhow::Result<OpDone>,
        sync_root: &Path,
        now: i64,
        outcome: &mut TransferLoopOutcome,
    ) -> anyhow::Result<Settled> {
        let op = claimed.op.clone();
        self.seam("outcome:before_tx");
        // §8.6 rule 6: an upload whose completion is recorded never parks, is never paused
        // and is never abandoned: whatever failed, its retry repeats the landing (rule 4).
        // Write-keyed: only a File Provider write records a completion.
        let completed = matches!(&result, Err(error) if engine_cause::<QueueStateMoved>(error).is_none())
            && claimed.write.is_some()
            && matches!(op.kind, OperationKind::UploadVersion | OperationKind::UploadFile)
            && self
                .db
                .get_upload_resume(&op.op_id)?
                .and_then(|resume| resume.completed_version)
                .is_some();
        match result {
            Ok(done) => {
                let release = match done {
                    OpDone::Remove { release } => {
                        if !self
                            .db
                            .finish_claimed(&op.op_id, &claimed.claim_id, release.as_deref())?
                        {
                            log_queue_state_moved(&op.op_id, "landing");
                            return Ok(Settled::Moved);
                        }
                        release
                    }
                    // The landing transaction removed the op.
                    OpDone::Removed { release } => release,
                    // LD-0113: a backup op dropped with no record; the next pass queues the file again.
                    OpDone::Dropped => {
                        outcome.retried_op_ids.push(op.op_id);
                        return Ok(Settled::Recorded);
                    }
                };
                // LD-0113: a backup claim never releases a path to unlink (its source is the person's own file).
                let release = match claimed.origin {
                    crate::state_db::OpOrigin::Backup => None,
                    crate::state_db::OpOrigin::Sync => release,
                };
                if let Some(path) = release.as_deref() {
                    crate::staged_payload::remove_or_log(&self.db, Path::new(path));
                }
                if let Some(file_id) = &op.file_id {
                    outcome.invalidated_item_ids.push(file_id.clone());
                }
                self.refusal_brake.landed(&op.kind);
                outcome.completed_op_ids.push(op.op_id);
                return Ok(match op.kind {
                    OperationKind::CreateFolder => Settled::FolderLanded,
                    OperationKind::UploadVersion | OperationKind::UploadFile => Settled::UploadLanded,
                    _ => Settled::Recorded,
                });
            }
            // The attempt already logged the step that found the op gone.
            Err(error) if engine_cause::<QueueStateMoved>(&error).is_some() => return Ok(Settled::Moved),
            Err(error) if !completed && engine_cause::<ParkNow>(&error).is_some() => {
                let reason = engine_cause::<ParkNow>(&error)
                    .map(|park| park.0)
                    .unwrap_or(ParkReason::BaseUnknown);
                if !self.db.park_claimed(&op.op_id, &claimed.claim_id, reason, now)? {
                    log_queue_state_moved(&op.op_id, "park");
                    return Ok(Settled::Moved);
                }
                log_parked(&op.op_id, op.file_id.as_deref(), reason);
                outcome.invalidated_item_ids.extend(op.file_id.clone());
                outcome.retried_op_ids.push(op.op_id);
            }
            // New bytes are where this rename took a shared file from. No try is used up: the delete that ends a save
            // takes back only a rename that was not tried. It is asked again after as long as it waits.
            Err(error) if engine_cause::<super::shared_create::StepOfASave>(&error).is_some() => {
                let wait = now
                    .saturating_sub(op.created_at)
                    .clamp(retry_delay_seconds(1), retry_delay_seconds(i64::MAX));
                if !self.db.record_attempt_claimed(
                    &op.op_id,
                    &claimed.claim_id,
                    op.attempts,
                    now.saturating_add(wait),
                    Some(crate::state_db::WAITS_FOR_ITEM_KEY),
                )? {
                    log_queue_state_moved(&op.op_id, "attempt");
                    return Ok(Settled::Moved);
                }
                if op.last_error.as_deref() != Some(crate::state_db::WAITS_FOR_ITEM_KEY) {
                    tracing::info!(op_id = %op.op_id, "a rename of a shared item waits: a new file is at its old place");
                }
                outcome.invalidated_item_ids.extend(op.file_id.clone());
                outcome.retried_op_ids.push(op.op_id);
            }
            // The delete of a shared item was refused for good: it is dropped, and the item is here again.
            Err(error) if !completed && self.is_refused_shared_trash(&op, &error) => {
                if engine_cause::<super::shared_create::SavedUnderOtherCapitals>(&error).is_some() {
                    // No delete of the person's: nothing to tell or list.
                    if !self.db.drop_refused_trash(&op, &claimed.claim_id, None)? {
                        log_queue_state_moved(&op.op_id, "shared_trash");
                        return Ok(Settled::Moved);
                    }
                    crate::state_db::note_places_freed();
                    tracing::info!(op_id = %op.op_id, "the delete of a shared item was a step of a save; the item is put back");
                } else if !self.put_back_a_delete(&op, &claimed.claim_id, true)? {
                    log_queue_state_moved(&op.op_id, "shared_trash");
                    return Ok(Settled::Moved);
                }
                outcome.invalidated_item_ids.extend(op.file_id.clone());
            }
            // A stale base never becomes valid again: the server's version only grows
            // (spec §8.4). A File Provider write parks at once, and so does every other
            // upload sent with a base (a sync-folder edit, task 1640), its bytes kept; an
            // upload without a base keeps today's retries.
            Err(error)
                if !completed
                    && init_conflict_class(&error) == Some(crate::api_client::InitConflictClass::StaleBase)
                    && (claimed.write.is_some() || op.base_version.is_some()) =>
            {
                if !self
                    .db
                    .park_claimed(&op.op_id, &claimed.claim_id, ParkReason::StaleBase, now)?
                {
                    log_queue_state_moved(&op.op_id, "park");
                    return Ok(Settled::Moved);
                }
                log_refused_upload(
                    &op,
                    op.attempts.saturating_add(1),
                    crate::api_client::InitConflictClass::StaleBase,
                    true,
                );
                if claimed.write.is_some()
                    && let Some(file_id) = op.file_id.as_deref()
                {
                    self.learn_refusing_version(file_id).await;
                }
                outcome.invalidated_item_ids.extend(op.file_id.clone());
                outcome.retried_op_ids.push(op.op_id);
            }
            // The item's key is not here yet: nothing was changed, and the change is asked again without using up its
            // attempts. For a new item in somebody else's folder a try is none: it rests, however many there are.
            Err(error) if !completed && upload_v2::waits_for_its_items_key(&error) => {
                let (attempts, wait) = if super::parent_trashed::makes_an_item(&op) {
                    (0, super::shared_create::NEW_IN_SHARE_WAIT_SECS)
                } else if Self::trash_was_never_sent(&op) {
                    // Nothing was sent, so it can still be taken back. It is asked again after as long as it waits.
                    let longest = retry_delay_seconds(i64::MAX);
                    (0, now.saturating_sub(op.created_at).clamp(retry_delay_seconds(1), longest))
                } else {
                    let attempts = next_attempt_count(op.attempts, op.max_attempts, AttemptCount::UpToTheBackoffCap);
                    (attempts, retry_delay_seconds(attempts))
                };
                if !self.db.record_attempt_claimed(
                    &op.op_id,
                    &claimed.claim_id,
                    attempts,
                    now.saturating_add(wait),
                    Some(crate::state_db::WAITS_FOR_ITEM_KEY),
                )? {
                    log_queue_state_moved(&op.op_id, "attempt");
                    return Ok(Settled::Moved);
                }
                if op.last_error.as_deref() != Some(crate::state_db::WAITS_FOR_ITEM_KEY) {
                    tracing::info!(op_id = %op.op_id, "a queued change waits for the key of its item");
                }
                outcome.invalidated_item_ids.extend(op.file_id.clone());
                outcome.retried_op_ids.push(op.op_id);
            }
            // LD-0113 §6.3: the server refused a change of a protected folder (the Backups root).
            // It never becomes allowed, so the op is dropped, never retried or held, and the local
            // state is put back.
            // Review (2026-11-07): a backup op is the backup's own write, not a drive change: nothing in the sync
            // root to put back and nothing to tell the person. It is dropped and the next pass decides again.
            Err(error)
                if !completed
                    && claimed.origin == crate::state_db::OpOrigin::Backup
                    && protected_folder_refusal(&error).is_some() =>
            {
                if !self.db.drop_backup_op_claimed(&op.op_id, &claimed.claim_id)? {
                    log_queue_state_moved(&op.op_id, "backup_protected");
                    return Ok(Settled::Moved);
                }
                tracing::warn!(op_id = %op.op_id, "backup: the server refused a backup write as protected; dropped");
                outcome.retried_op_ids.push(op.op_id);
            }
            // 0.9.3: its folder is in the Trash, so it was not sent: no attempt is of use until that changes. It
            // stops as given up; `repair_ops_under_trashed` makes it due again, on a Mac `send_on_in_restored_folders`.
            Err(error) if engine_cause::<FolderInTrash>(&error).is_some() => {
                if !self.db.record_attempt_claimed(
                    &op.op_id,
                    &claimed.claim_id,
                    op.max_attempts,
                    now,
                    Some(&error.to_string()),
                )? {
                    log_queue_state_moved(&op.op_id, "attempt");
                    return Ok(Settled::Moved);
                }
                self.abandon_upload_after_give_up(&op).await;
                tracing::info!(op_id = %op.op_id, "a queued change stopped: its folder is in the Trash");
                outcome.invalidated_item_ids.extend(op.file_id.clone());
                outcome.retried_op_ids.push(op.op_id);
            }
            // A rename 0.8.25 could not send, of an item renamed or moved elsewhere since: it stops, listed, and the
            // account keeps the newer one, which comes here with the next full list. The mark goes last: cut before
            // that, a later Try again asks the account once more.
            Err(error) if engine_cause::<super::release_refused::ChangedElsewhere>(&error).is_some() => {
                if !self.db.record_attempt_claimed(
                    &op.op_id,
                    &claimed.claim_id,
                    op.max_attempts,
                    now,
                    Some(&error.to_string()),
                )? {
                    log_queue_state_moved(&op.op_id, "attempt");
                    return Ok(Settled::Moved);
                }
                self.db.too_old_rename_stopped(&op.op_id)?;
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                {
                    self.put_back_a_refused_rename(&op, &error, outcome);
                    self.db.request_resnapshot()?;
                }
                tracing::info!(op_id = %op.op_id, "a queued change stopped: renamed or moved elsewhere since");
                outcome.retried_op_ids.push(op.op_id);
            }
            Err(error) if !completed && protected_folder_refusal(&error).is_some() => {
                if !self.db.finish_claimed(&op.op_id, &claimed.claim_id, None)? {
                    log_queue_state_moved(&op.op_id, "protected");
                    return Ok(Settled::Moved);
                }
                let words = protected_folder_refusal(&error).unwrap_or_default();
                self.restore_after_protected_refusal(&op, sync_root, &words);
                // The Files window moved the row when it queued the op; the server will never have the change. (On
                // Windows `restore_after_protected_refusal` did that already.)
                #[cfg(target_os = "macos")]
                self.put_back_a_refused_rename(&op, &error, outcome);
                outcome.invalidated_item_ids.extend(op.file_id.clone());
            }
            // The move this save carried was refused for good and is put back: the edit is due again at once, for
            // the folder its file is in now. No attempt of the edit's own.
            Err(error) if engine_cause::<SaveMovePutBack>(&error).is_some() => {
                if !self.db.record_attempt_claimed(
                    &op.op_id,
                    &claimed.claim_id,
                    op.attempts,
                    now,
                    Some(&error.to_string()),
                )? {
                    log_queue_state_moved(&op.op_id, "attempt");
                    return Ok(Settled::Moved);
                }
                outcome.invalidated_item_ids.extend(op.file_id.clone());
                outcome.retried_op_ids.push(op.op_id);
            }
            // The account does not restore an item that was put back here: it was deleted for good, or the account refuses.
            // Asked again it says the same. Its rows can be live here only because it was put back, so the account's list
            // is asked: an item it leaves out goes here (`drop_absent_rows_with`), and its files stay as new ones.
            Err(error) if self.is_refused_restore(&op, &error) => {
                self.db.request_resnapshot()?;
                if !self.db.record_attempt_claimed(
                    &op.op_id,
                    &claimed.claim_id,
                    op.max_attempts,
                    now,
                    Some(&error.to_string()),
                )? {
                    log_queue_state_moved(&op.op_id, "attempt");
                    return Ok(Settled::Moved);
                }
                tracing::info!(op_id = %op.op_id, "a deleted item that was put back could not be restored; the list of the account is asked for");
                outcome.invalidated_item_ids.extend(op.file_id.clone());
                outcome.retried_op_ids.push(op.op_id);
            }
            Err(error) => {
                let finder_write = claimed.write.is_some()
                    && matches!(op.kind, OperationKind::UploadVersion | OperationKind::UploadFile);
                // §8.4: for a File Provider write, a refusal the person cures is a quota refusal.
                let class = if finder_write && is_curable_refusal(&error) {
                    OperationFailureClass::Quota
                } else {
                    classify_operation_error(&error.to_string())
                };
                outcome.link_failed |= crate::link_health::classify_error(&error).is_some();
                outcome.session_refused |= class == OperationFailureClass::Auth;
                let waits = if completed || finder_write {
                    None
                } else {
                    super::retry_rule::waiting_cures(&op, class, &error)
                };
                if waits == Some(AttemptState::AccountRefused) {
                    self.refusal_brake.refused(&op.kind);
                }
                outcome.account_refused |=
                    waits == Some(AttemptState::AccountRefused) || (finder_write && is_curable_refusal(&error));
                // m-11: a recorded completion is never paused (a busy database reads as
                // `Locked`), because a paused op is not listed again.
                let stage = if completed {
                    AttemptState::Completed
                } else if let Some(waits) = waits {
                    waits
                } else if !finder_write {
                    AttemptState::Upload
                } else if finder_write_failure_is_transient(class, &error) {
                    AttemptState::FinderWriteTransient
                } else {
                    AttemptState::FinderWriteFinal
                };
                // Fix-all 2, item 17 (0.9.4: on Windows too): a rename or move the server refused for good. Its row
                // was moved by the Files window (or the watcher) when the op was queued, and it holds against the
                // server's rows until the op is gone or put back: the old place comes back here, with the file under
                // a folder's new name.
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                let refused_rename = !completed
                    && waits.is_none()
                    && is_final_refusal(class, &error)
                    // mac-276: a 404 before the item's create has landed is "not yet": retried, never put back.
                    // A folder the server does not have yet is a 400.
                    && !(matches!(error_http_status(&error), Some(400 | 404)) && self.create_not_landed(&op));
                match failed_attempt_rule(class, stage) {
                    // Asked again it is refused again, and until then the item would be hidden here.
                    FailedAttemptRule::Pause(OperationPauseReason::Permission)
                        if Self::is_ended_delete(&op, &claimed.origin, &error) =>
                    {
                        if !self.put_back_a_delete(&op, &claimed.claim_id, true)? {
                            log_queue_state_moved(&op.op_id, "trash");
                            return Ok(Settled::Moved);
                        }
                        outcome.invalidated_item_ids.extend(op.file_id.clone());
                    }
                    FailedAttemptRule::Pause(reason) => {
                        if !self.db.record_pause_claimed(
                            &op.op_id,
                            &claimed.claim_id,
                            reason,
                            Some(&error.to_string()),
                            now,
                        )? {
                            log_queue_state_moved(&op.op_id, "pause");
                            return Ok(Settled::Moved);
                        }
                        #[cfg(any(target_os = "macos", target_os = "windows"))]
                        if refused_rename {
                            self.put_back_a_refused_rename(&op, &error, outcome);
                            if op.kind == OperationKind::MoveFile
                                && op.file_id.as_deref().is_some_and(|id| super::refused_deletes::is_share_root(&self.db, id))
                            {
                                super::refused_deletes::tell_refused(true);
                            }
                        }
                        // Finder shows with the file why it is not sent.
                        #[cfg(target_os = "macos")]
                        if class == OperationFailureClass::Permission
                            && matches!(op.kind, OperationKind::UploadVersion | OperationKind::UploadFile)
                        {
                            outcome.invalidated_item_ids.extend(op.file_id.clone());
                        }
                        outcome.paused_op_ids.push(op.op_id);
                    }
                    // The park settled the row in its transaction (spec §9.2).
                    FailedAttemptRule::Park(reason) => {
                        if !self.db.park_claimed(&op.op_id, &claimed.claim_id, reason, now)? {
                            log_queue_state_moved(&op.op_id, "park");
                            return Ok(Settled::Moved);
                        }
                        log_parked(&op.op_id, op.file_id.as_deref(), reason);
                        outcome.invalidated_item_ids.extend(op.file_id.clone());
                        outcome.retried_op_ids.push(op.op_id);
                    }
                    FailedAttemptRule::Retry(count) => {
                        // Task 2054: a strict storage-country refusal is the server's state, not this file's
                        // fault: the file stays queued and never uses up its attempts. Say the country.
                        outcome.refused_for_now |= engine_cause::<crate::api_client::DesktopApiError>(&error)
                            .is_some_and(ApiClient::is_refused_for_now);
                        let other_upload_open =
                            init_conflict_class(&error) == Some(crate::api_client::InitConflictClass::InProgress);
                        let count = if let Some(refused) = engine_cause::<StorageCountryRefused>(&error) {
                            outcome.storage_country_refusals.push(StorageCountryRefusal {
                                op_id: op.op_id.clone(),
                                country: refused.country.clone().unwrap_or_default(),
                            });
                            AttemptCount::UpToTheBackoffCap
                        } else if count == AttemptCount::UsesUp && error_http_status(&error) == Some(429) {
                            // The account is asked to slow down: not this change's fault. Several changes are in
                            // flight when that comes, and a burst of them must never use up what is left of each.
                            AttemptCount::UpToTheBackoffCap
                        } else if engine_cause::<super::shared_create::KeyWriteBusy>(&error).is_some() {
                            // Another sharing change of the folder runs, perhaps the key of a file sent beside this one.
                            AttemptCount::UpToTheBackoffCap
                        } else if other_upload_open {
                            // Another upload of the file is not finished: this one goes when that one ends.
                            AttemptCount::UpToTheBackoffCap
                        } else {
                            count
                        };
                        // 0.9.4: a rename or move that waiting cures (no connection, a 5xx, a lock) is still sent when that
                        // is over. So is one whose item, or the folder it goes into, is not made yet, however long the
                        // account refuses that folder: a 400 or 404 is no refusal then, and the row keeps the answer.
                        #[cfg(any(target_os = "macos", target_os = "windows"))]
                        let count = if count == AttemptCount::UsesUp
                            && matches!(op.kind, OperationKind::RenameFile | OperationKind::MoveFile)
                            && !refused_rename
                            && (finder_write_failure_is_transient(class, &error)
                                || (self.waits_for_a_create(&op) && !self.holds_back_a_later_change(&op)?))
                        {
                            AttemptCount::UpToTheBackoffCap
                        } else {
                            count
                        };
                        // §8.6 rule 6 and §8.4: a recorded completion, and a File Provider
                        // write whose failure waiting cures, keep retrying on the normal
                        // backoff and never use up their attempts.
                        let uses_up_attempts = count == AttemptCount::UsesUp;
                        let attempts = next_attempt_count(op.attempts, op.max_attempts, count);
                        if uses_up_attempts
                            && attempts >= op.max_attempts
                            && Self::is_ended_delete(&op, &claimed.origin, &error)
                        {
                            if !self.put_back_a_delete(&op, &claimed.claim_id, false)? {
                                log_queue_state_moved(&op.op_id, "trash");
                                return Ok(Settled::Moved);
                            }
                            outcome.invalidated_item_ids.extend(op.file_id.clone());
                            return Ok(Settled::Moved);
                        }
                        if completed {
                            log_completed_landing_retried(&op.op_id, op.file_id.as_deref(), attempts);
                        }
                        if matches!(op.kind, OperationKind::UploadVersion | OperationKind::UploadFile)
                            && error_http_status(&error) == Some(409)
                        {
                            let class =
                                init_conflict_class(&error).unwrap_or(crate::api_client::InitConflictClass::Other);
                            log_refused_upload(&op, attempts, class, false);
                        }
                        let next_retry_at =
                            now.saturating_add(super::retry_rule::wait_seconds(count, op.attempts, attempts));
                        // Its last try: as for a restore the account refuses.
                        if op.kind == OperationKind::RestoreFile && uses_up_attempts && attempts >= op.max_attempts {
                            self.db.request_resnapshot()?;
                        }
                        let why = if engine_cause::<crate::api_client::ParentTrashed>(&error).is_some() {
                            "the server refused it (409): the folder is in the Trash".to_string()
                        } else if self.trash_never_left(&op, &error) {
                            crate::state_db::NO_CONNECTION.to_string()
                        } else if other_upload_open {
                            crate::state_db::WAITS_FOR_OTHER_UPLOAD.to_string()
                        } else if super::line_waits::is_the_line(&error) {
                            crate::state_db::WAITS_FOR_LINE.to_string()
                        } else {
                            super::retry_rule::kept_reason(stage, class, &error, error.to_string())
                        };
                        if !self.db.record_attempt_claimed(
                            &op.op_id,
                            &claimed.claim_id,
                            attempts,
                            next_retry_at,
                            Some(&why),
                        )? {
                            log_queue_state_moved(&op.op_id, "attempt");
                            return Ok(Settled::Moved);
                        }
                        super::line_waits::note_failed_try(&op.op_id, &error, next_retry_at);
                        // Finder shows with the file why it is not sent.
                        #[cfg(target_os = "macos")]
                        if matches!(op.kind, OperationKind::UploadVersion | OperationKind::UploadFile)
                            && matches!(
                                why.as_str(),
                                crate::state_db::WAITS_FOR_SPACE | crate::state_db::WAITS_FOR_ACCOUNT
                            )
                        {
                            outcome.invalidated_item_ids.extend(op.file_id.clone());
                        }
                        if uses_up_attempts && attempts >= op.max_attempts {
                            // A File Provider write parked by the queue's rule: its line, once,
                            // after the record committed. A 409 says so on its own line above.
                            if finder_write && error_http_status(&error) != Some(409) {
                                log_parked_attempts_used_up(&op.op_id, op.file_id.as_deref());
                            }
                            self.abandon_upload_after_give_up(&op).await;
                            // Its attempts are used up, so it has parked by the queue's rule,
                            // and the attempt's transaction settled the row (spec §9.2).
                            outcome.invalidated_item_ids.extend(op.file_id.clone());
                        }
                        // A rename or move the server answered for good (a 403 never gets here: it pauses), or one
                        // given up, is not coming: the old place is the server's. On Windows only one that is both: it
                        // is tried until then (the entry on disk would go back and forth), and one given up for another
                        // reason was never refused: the person's name stays, and it holds the row.
                        #[cfg(any(target_os = "macos", target_os = "windows"))]
                        let given_up = uses_up_attempts && attempts >= op.max_attempts;
                        #[cfg(target_os = "macos")]
                        let put_back = refused_rename || given_up;
                        // One that says "later" is an answer of the server too, once the attempts are used up.
                        #[cfg(target_os = "windows")]
                        let put_back = given_up
                            && (refused_rename
                                || engine_cause::<crate::api_client::MoveConflictRefused>(&error).is_some());
                        #[cfg(any(target_os = "macos", target_os = "windows"))]
                        if put_back {
                            self.put_back_a_refused_rename(&op, &error, outcome);
                        }
                        outcome.retried_op_ids.push(op.op_id);
                    }
                }
            }
        }
        Ok(Settled::Recorded)
    }

    /// `op` waits. A trash that waits only for a rename of its item that waits for the item's key goes at the next step,
    /// without that rename ([`StateDb::drop_renames_without_key`]).
    fn trash_goes_without_a_key(&self, op: &PendingOperation, sync_root: &Path) -> Result<(), EngineError> {
        if op.kind != OperationKind::TrashFile {
            return Ok(());
        }
        let free = |rel: &str| super::release_refused::nothing_is_at(sync_root, rel);
        if self.db.drop_renames_without_key(&op.op_id, &free)? > 0 {
            tracing::info!(op_id = %op.op_id, "a delete does not wait for a rename that waits for the key of its item");
        }
        Ok(())
    }

    /// Whether the restore `op` ends with this failure: the account has the item no more (404; not while the item itself is
    /// still to be made there), or refuses it. What waiting cures does not end it.
    fn is_refused_restore(&self, op: &PendingOperation, error: &anyhow::Error) -> bool {
        if op.kind != OperationKind::RestoreFile {
            return false;
        }
        let class = classify_operation_error(&error.to_string());
        super::retry_rule::waiting_cures(op, class, error).is_none()
            && match error_http_status(error) {
                Some(404) => op.file_id.as_deref().is_some_and(|id| matches!(self.db.create_is_queued(id), Ok(false))),
                _ => class == OperationFailureClass::Permission,
            }
    }

    /// mac-276: the item (or its folder) of `op` still has a create waiting in the queue.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub(super) fn create_not_landed(&self, op: &PendingOperation) -> bool {
        let Some(file_id) = op.file_id.as_deref() else {
            return false;
        };
        self.db
            .has_queued_create_for(file_id, op.parent_id.as_deref())
            .unwrap_or(false)
            // A file made in the sync folder is queued as an upload that says so.
            || self.db.has_unsent_create(file_id).unwrap_or(true)
    }

    /// Whether `op`, a rename or move, is asked again however often it is refused, as its item or the folder it goes into is
    /// not made yet. On a Mac not for a create that stopped or was given up: nothing else ends the move there, and until it
    /// is put back the file is shown where the account does not have it, with later saves stopped behind it.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn waits_for_a_create(&self, op: &PendingOperation) -> bool {
        if !cfg!(target_os = "macos") {
            return self.create_not_landed(op);
        }
        op.file_id
            .as_deref()
            .is_some_and(|file_id| self.db.has_tried_create_for(file_id, op.parent_id.as_deref()).unwrap_or(true))
    }

    /// Whether the item of `op`, a move into a folder that is not made yet, was deleted or moved on after it. A Mac sends
    /// that only once `op` is over (`StateDb::claim_operation`; elsewhere the claim ends such a move itself), so `op` uses
    /// up its tries then: a delete must not wait for a folder the account may never take.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn holds_back_a_later_change(&self, op: &PendingOperation) -> Result<bool, EngineError> {
        let (true, Some(file_id)) = (cfg!(target_os = "macos"), op.file_id.as_deref()) else {
            return Ok(false);
        };
        let queued = self.db.list_operations_for_file(file_id)?;
        let mut later = queued.iter().skip_while(|queued| queued.op_id != op.op_id).skip(1);
        Ok(later.any(|later| match later.kind {
            OperationKind::TrashFile => true,
            OperationKind::MoveFile | OperationKind::UploadVersion => later.parent_id != op.parent_id,
            _ => false,
        }))
    }

    /// Fix-all 2, item 17: `op` is a rename or move of the Files window that the server will never have (it
    /// refused it for good, or the attempts are used up). The window moved the row when it queued the op, so the old
    /// place is put back here (`StateDb::put_back_refused_rename`: the row and a folder's descendants, the change logged
    /// for Finder, the hold on the row let go), and the item is signalled by the caller's `invalidated_item_ids`.
    /// The op stays in the queue for the words the window has for a change that was not sent.
    /// 0.9.4, on Windows: a rename or move made in the folder too. The row's change writes a line, and the mover brings
    /// the entry back (`follow_places`). Not an item the server never had: its name is only this PC's to say.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn put_back_a_refused_rename(&self, op: &PendingOperation, error: &anyhow::Error, outcome: &mut TransferLoopOutcome) {
        if !matches!(op.kind, OperationKind::RenameFile | OperationKind::MoveFile) {
            return;
        }
        // A Mac comes here only with an answer that is about the item itself, or with a move that has to make way for a
        // later change (`holds_back_a_later_change`).
        if cfg!(target_os = "windows") && self.create_not_landed(op) {
            return;
        }
        // On Windows the pull says what is in the Trash.
        let item_in_trash = cfg!(target_os = "macos")
            && engine_cause::<crate::api_client::MoveConflictRefused>(error)
                .is_some_and(|refused| refused.conflict == crate::api_client::MoveConflict::ItemTrashed);
        // Read again: a pull may have taken the item to another folder while the op was being sent.
        let queued = self.db.get_operation(&op.op_id).ok().flatten();
        let put_back = self.db.put_back_refused_rename(queued.as_ref().unwrap_or(op), item_in_trash);
        if item_in_trash && let Some(file_id) = op.file_id.as_deref() {
            // The server's Trash has it: so has this one, in the folder it was in.
            match self.db.mark_subtree_trashing(file_id) {
                Ok(marked) => outcome
                    .invalidated_item_ids
                    .extend(marked.into_iter().map(|row| row.file_id)),
                Err(error) => tracing::warn!(op_id = %op.op_id, error = %error, "a trashed item could not be marked"),
            }
        }
        match put_back {
            Ok(true) => {
                // Zero-knowledge: the op and the item by id only.
                tracing::warn!(
                    op_id = %op.op_id,
                    file_id = op.file_id.as_deref().unwrap_or_default(),
                    "a refused rename or move was put back"
                );
                outcome.invalidated_item_ids.extend(op.file_id.clone());
            }
            Ok(false) => {}
            Err(error) => tracing::warn!(
                op_id = %op.op_id,
                error = %error,
                "a refused rename or move could not be put back"
            ),
        }
    }

    /// LD-0113 §6.3: after the server refused `op` as a change of a protected folder. A trash put the
    /// row in `Trashing` (the local delete): it is live again, and on Windows its placeholder comes back
    /// now. A rename or move moved its row: on Windows it goes back here, and the entry follows it
    /// (`follow_places`); on macOS the item's signal makes Finder read the server's name back.
    fn restore_after_protected_refusal(
        &self,
        op: &PendingOperation,
        #[cfg_attr(not(target_os = "windows"), allow(unused_variables))] sync_root: &Path,
        words: &str,
    ) {
        if op.kind == OperationKind::TrashFile
            && let Some(file_id) = op.file_id.as_deref()
            && let Err(e) = self.db.untrash_subtree(file_id)
        {
            tracing::warn!(error = %e, file_id = %file_id, "protected folder: could not put the row back");
        }
        #[cfg(target_os = "windows")]
        if matches!(op.kind, OperationKind::RenameFile | OperationKind::MoveFile)
            && let Err(e) = self.db.revert_app_rename(op)
        {
            tracing::warn!(error = %e, "protected folder: a refused rename could not be put back");
        }
        #[cfg(target_os = "windows")]
        {
            crate::backup_protect::restore_placeholders_soon(self.db.clone(), sync_root);
            crate::backup_protect::note_refusal(if words.is_empty() {
                beebeeb_core::backup::MSG_DELETE
            } else {
                words
            });
        }
        #[cfg(not(target_os = "windows"))]
        let _ = words;
        // Zero-knowledge: the op and the item by id only.
        tracing::warn!(
            op_id = %op.op_id,
            file_id = op.file_id.as_deref().unwrap_or_default(),
            kind = ?op.kind,
            "the server refused a change of a protected folder; the op is dropped and the item put back"
        );
    }

    /// The hand-over committed (spec §8.4): one line, then the retired copy is unlinked,
    /// after the commit (S6).
    /// LD-0113: a backup op is never a Finder write, so the claim never hands a predecessor over to one
    /// (`claim_operation` skips the hand-over for `origin = 'backup'`) and this never unlinks for one.
    fn after_hand_over(&self, successor: &PendingOperation, took_over: &TookOver) {
        log_took_over(&successor.op_id, successor.file_id.as_deref(), &took_over.parked_op_id);
        if let Some(path) = took_over.released_payload.as_deref() {
            crate::staged_payload::remove_or_log(&self.db, Path::new(path));
        }
    }

    /// 0.9.4: whether the server has the folder of this create already: its answer was lost (the network, a stop). Asked
    /// again it answers 500 for good, because the id is taken. The folder's row knows once the server's own list named
    /// it; a row in the Trash never hears of it, so a retry asks. A first try costs nothing.
    async fn folder_create_landed(&self, op: &PendingOperation) -> Result<bool, EngineError> {
        let Some(file_id) = op.file_id.as_deref() else {
            return Ok(false);
        };
        if let Some(row) = self.db.get_file(file_id)?.filter(|row| row.remote_updated_at > 0) {
            self.own_folder_landed(op, row.parent_id.as_deref())?;
            return Ok(true);
        }
        // A new item in somebody else's folder that has to wait is not sent.
        self.wait_for_new_in_share(op).await?;
        // A new folder in somebody else's folder under a foreign-class id: its own create in the share may be there
        // already (its answer lost), and its move to an own folder is its own op. The server is asked at every try: a
        // key write that was held leaves the attempts at 0.
        let foreign = matches!(
            beebeeb_core::item_id::item_class(file_id),
            Ok(beebeeb_core::item_id::ItemClass::Foreign)
        );
        if foreign && matches!(
            self.db.place_of_new(op.parent_id.as_deref())?,
            crate::state_db::PlaceOfNew::OwnDrive
        ) {
            return match self.api.get_file(file_id).await {
                Ok(_) => Ok(true),
                // Not there: it was moved out before it was sent, and goes as an own folder.
                Err(error) if error_http_status(&error) == Some(404) => {
                    self.new_folder_gets_its_id(op).await.map(|()| false)
                }
                Err(error) => Err(error.into()),
            };
        }
        if op.attempts == 0 && !foreign {
            return Ok(false);
        }
        match self.api.get_file(file_id).await {
            Ok(_) => Ok(true),
            Err(error) if error_http_status(&error) == Some(404) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Run one claimed op, and say what the runner still does after it (`OpDone`).
    async fn execute_operation(
        &self,
        claimed: &ClaimedOp,
        sync_root: &Path,
        now: i64,
        post_complete_errors: &mut Vec<String>,
    ) -> Result<OpDone, EngineError> {
        let op = &claimed.op;
        // LD-0113: a backup op runs the backup uploader only (`backup_upload.rs`).
        if claimed.origin == crate::state_db::OpOrigin::Backup {
            return self.upload_backup(claimed, post_complete_errors).await;
        }
        if self.stops_under_trashed(claimed)? {
            return Err(anyhow::Error::new(FolderInTrash).into());
        }
        match op.kind {
            OperationKind::PinTree => Ok(OpDone::Remove { release: None }),
            OperationKind::HydrateFile => {
                let file_id = op
                    .file_id
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("hydrate operation missing file_id"))?;
                // The op names a path of the row's side; the file is written where the item's entry is.
                let target = match op.target_path.clone() {
                    Some(target) => Some(target),
                    None => self.db.get_file(file_id)?.map(|entry| entry.path),
                };
                let Some(target) = target else {
                    return Err(anyhow::anyhow!("hydrate operation target missing from state").into());
                };
                let dest = try_entry_place(&self.db, sync_root, file_id, &target)?;
                // Task 2523 (review P1-1): a re-download of a copy behind its version writes only into the file's own
                // place, where the hydrate's guards look. A destination the row has left (moved since it was queued)
                // may hold the person's file at the old name: the re-download is dropped, never written there.
                if super::stale_copies::is_tick_fetch(op)
                    && !self.dest_is_files_sync_folder_place(file_id, &dest, &[sync_root])?
                {
                    tracing::info!(file_id = %file_id, "stale copy: the file moved since its re-download was queued; dropped");
                    return Ok(OpDone::Remove { release: None });
                }
                match self.hydrate_queued(file_id, &dest, &[sync_root]).await {
                    Ok(()) => {}
                    // Task 2523: a re-download of a copy behind the current version met a change made since its
                    // pass checked the bytes. The change keeps its bytes; the re-download is dropped, never retried
                    // over it (the pass does not queue it again while the bytes differ from the agreed content).
                    Err(error) if super::stale_copies::tick_fetch_met_a_change(op, &error) => {
                        tracing::info!(file_id = %file_id, "stale copy: changed since it was checked; kept as it is");
                    }
                    Err(error) => return Err(error.into()),
                }
                Ok(OpDone::Remove { release: None })
            }
            OperationKind::CreateFolder => {
                let metadata = operation_metadata(op)?;
                let name = metadata["name_encrypted"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("create folder operation missing encrypted name"))?;
                if !self.folder_create_landed(op).await? {
                    let whose = if self.share_around(op.parent_id.as_deref())?.is_some() {
                        crate::api_client::SealedFor::ItsOwner
                    } else {
                        crate::api_client::SealedFor::ThisAccount
                    };
                    self.api
                        .create_folder_for(name, op.parent_id.as_deref(), op.file_id.as_deref(), whose)
                        .await?;
                }
                // A new folder in somebody else's folder: it counts as part of the share before its key goes in and
                // before the op leaves the queue.
                self.mark_new_in_share(op.file_id.as_deref().unwrap_or_default(), op.parent_id.as_deref())?;
                // A new folder in somebody else's folder: its key goes into the share after the folder exists and
                // before the op leaves the queue (repeated after a restart: the write is idempotent).
                self.write_new_folder_key(op).await?;
                Ok(OpDone::Remove { release: None })
            }
            OperationKind::MoveFile | OperationKind::RenameFile => {
                let file_id = op
                    .file_id
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("metadata operation missing file_id"))?;
                self.a_save_is_no_rename(op, sync_root)?;
                // A19: a move out of a shared folder adopts every foreign item
                // it takes with it (folders included) before the server hears
                // of the move; otherwise the move is refused with the reason.
                // The source side is the op's `vacated_parent_id`: a local
                // rename already moved the row, so reading it would see the
                // destination (P1-2).
                let metadata = operation_metadata(op)?;
                let shared = self.shared_material_of(op, file_id).await?;
                // A rename that is taken back in case it had reached the server (`take_back_a_save_rename`): it did not,
                // or somebody renamed the item since, and that name stands.
                let name_stands = shared.as_ref().is_some_and(|item| {
                    metadata["takes_back"].as_str().is_some_and(|taken_back| !item.is_called(taken_back))
                });
                // The same for the folder of a move that is taken back (`vacated_parent_id`): the server has the item in
                // another one than that, so it stays there.
                let taken_from = metadata["vacated_parent_id"].as_str().filter(|_| metadata["takes_back"].is_string());
                let folder_stands = match (shared.as_ref().and_then(|item| item.parent_id.as_deref()), taken_from) {
                    (Some(served), Some(taken_from)) => {
                        served != taken_from && self.db.resolve_alias(taken_from)?.as_deref() != Some(served)
                    }
                    _ => false,
                };
                // A move that kept the name has none to give back.
                let nothing_to_send = match op.kind {
                    OperationKind::RenameFile => name_stands,
                    _ => folder_stands && (name_stands || metadata["takes_back"] == metadata["display_name"]),
                };
                if nothing_to_send {
                    tracing::info!(op_id = %op.op_id, "a rename that was taken back is not at the server; nothing is sent");
                    return Ok(OpDone::Remove { release: None });
                }
                // A rename the server refused only because the app was too old: the account's newer name or place stands.
                if self.changed_elsewhere(op, &metadata, shared.as_ref()).await? {
                    return Err(anyhow::Error::new(super::release_refused::ChangedElsewhere).into());
                }
                // An item of somebody else's share is its owner's to adopt: whether it may move is the server's answer.
                if op.kind == OperationKind::MoveFile && shared.is_none() {
                    self.adopt_foreign_subtree(
                        file_id,
                        metadata["vacated_parent_id"].as_str(),
                        op.parent_id.as_deref(),
                    )
                    .await?;
                }
                // The queued name, sealed again when the item's record moved on since it was queued:
                // on the record the server holds now, which another device may have moved.
                let name = match (&shared, metadata["name_encrypted"].as_str()) {
                    // A move that keeps the name sends none: the item may have a newer one by now.
                    (Some(_), _) if name_stands || metadata["name_changed"].as_bool() == Some(false) => None,
                    // On a Mac the row's name can be one it has only there (`StateDb::free_shared_place`).
                    (Some(_), _)
                        if cfg!(target_os = "macos")
                            && op.kind == OperationKind::MoveFile
                            && metadata["vacated_path"].as_str().and_then(|path| path.rsplit('/').next())
                                == metadata_display_name(&metadata, op).as_deref() =>
                    {
                        None
                    }
                    (Some(item), _) => {
                        let name = metadata_display_name(&metadata, op)
                            .ok_or_else(|| anyhow::anyhow!("a rename or move without a name"))?;
                        // A shared folder's own place on this PC can have a mark after its name; its owner's name has none.
                        let share = super::refused_deletes::is_share_root(&self.db, file_id);
                        let name = if share { crate::shared_container::without_mark(&name, file_id) } else { &name };
                        Some(item.seal_new_name(name)?)
                    }
                    (None, Some(queued)) => Some(self.queued_name_on_the_served_record(file_id, queued).await?),
                    (None, None) => None,
                };
                let name = name.as_deref();
                // Spec §7.2 (final review): a rename leaves the parent alone; a move names its
                // target, the top level (no parent) included.
                let parent = match op.kind {
                    OperationKind::MoveFile if !folder_stands => {
                        crate::api_client::ParentChange::to(op.parent_id.as_deref())
                    }
                    _ => crate::api_client::ParentChange::Unchanged,
                };
                self.api
                    .update_metadata_for(file_id, name, parent, upload_v2::sealed_for(shared.as_ref()))
                    .await?;
                #[cfg(target_os = "macos")]
                crate::owner_keys::note_owner_only_move(&metadata);
                Ok(OpDone::Remove { release: None })
            }
            OperationKind::TrashFile => {
                let file_id = op
                    .file_id
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("trash operation missing file_id"))?;
                let activity_entry = self.db.get_file(file_id)?;
                // Server-authoritative deletion (task 0802). `trash_file` calls
                // `.error_for_status()`, so an `Ok` here means the server returned
                // HTTP 2xx for `DELETE /files/{id}` (it set `is_trashed=TRUE` and
                // emitted a `file_trash` sync op).
                //
                // We deliberately DO NOT delete the local row here. The row was
                // parked in `Trashing` by `watcher::handle_delete`; we KEEP it in
                // `Trashing` as the durable hidden-locally marker. Returning `Ok`
                // makes `process_due_operations` REMOVE this op — so the
                // `Trashing` status (not the op) is now what protects the row.
                //
                // Why not delete now: deleting + a same-tick / replica-lagged
                // `/sync/snapshot` that still lists the (just-trashed) file would
                // re-insert a FRESH `CloudOnly` row and re-mint the placeholder —
                // the "deleted file comes back" race. Instead we let convergence
                // happen authoritatively: while the snapshot still lists the file
                // the `Trashing` guard in `process_metadata_row` preserves it; once
                // the trash propagates the file is ABSENT from the snapshot and
                // `prune_absent` removes the (now op-less) `Trashing` row. If the
                // `file_trash` op echo arrives first, `apply_sync_op` deletes the
                // row directly — either path converges.
                // Nothing is sealed for a trash. Somebody else's item is said to be that; the same goes for one queued as
                // part of a share whose row is not here any more.
                let whose = if is_shared_item(&self.db, file_id)?
                    || super::parent_trashed::is_shared(op)
                    || (self
                        .share_around(activity_entry.as_ref().and_then(|entry| entry.parent_id.as_deref()))?
                        .is_some()
                        && !self.db.create_is_queued(file_id)?)
                {
                    crate::api_client::SealedFor::ItsOwner
                } else {
                    crate::api_client::SealedFor::ThisAccount
                };
                // What replaces it is not sent: its owner would be left with neither of the two.
                if whose == crate::api_client::SealedFor::ItsOwner
                    && let Some(entry) = &activity_entry
                    && self.its_replacement_waits(sync_root, entry, op.created_at)?
                {
                    if Self::trash_was_never_sent(op) && self.is_saved_under_other_capitals(sync_root, entry)? {
                        return Err(anyhow::Error::new(super::shared_create::SavedUnderOtherCapitals).into());
                    }
                    return Err(upload_v2::item_key_not_here());
                }
                self.api.trash_file(file_id, whose).await?;
                self.db.forget_ended_moves(file_id)?;
                self.db.forget_refused_delete(file_id)?;
                // `now` is when this pass began, which can be before the delete was asked for.
                self.db.note_folder_trash_sent(file_id, now.max(op.created_at))?;
                if let Some(entry) = activity_entry {
                    record_moved_to_trash_activity(self.db.as_ref(), file_id, &entry.path, now.max(op.created_at))?;
                }
                // Trace logs keep only the opaque id; plaintext names stay in the
                // local state DB, where file paths already live.
                tracing::info!(
                    file_id = %file_id,
                    "trash op: server DELETE /files/{{id}} returned 2xx — keeping row Trashing, dropping op"
                );
                Ok(OpDone::Remove { release: None })
            }
            OperationKind::RestoreFile => {
                let file_id = op
                    .file_id
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("restore file operation missing file_id"))?;
                // What an undo of its delete needs went when it was put back. What is kept now is of a newer delete.
                let answer = self.api.restore_file(file_id).await?;
                #[cfg(target_os = "macos")]
                self.leave_what_stays_in_trash(op, &answer).await;
                #[cfg(not(target_os = "macos"))]
                let _ = answer;
                Ok(OpDone::Remove { release: None })
            }
            OperationKind::RestoreVersion => {
                let file_id = op
                    .file_id
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("restore operation missing file_id"))?;
                let metadata = operation_metadata(op)?;
                let version_id = metadata["version_id"]
                    .as_str()
                    .or(op.base_object_version_id.as_deref())
                    .ok_or_else(|| anyhow::anyhow!("restore operation missing version id"))?;
                // Spec §5.4 row 10: the restore's version becomes current, so the
                // system re-downloads the restored bytes instead of keeping a token.
                #[cfg(target_os = "macos")]
                {
                    let response = self.restore_version_checked(file_id, version_id).await?;
                    self.seam("restore:after_server");
                    // The server has restored, and each restore mints a version: a
                    // retry would make another. A local failure is left to a snapshot
                    // to repair, and the op completes. A fixed category only: the
                    // error can carry a path (spec §11).
                    if self
                        .db
                        .apply_restore_response(
                            file_id,
                            response["version_number"].as_i64(),
                            response["current_object_version_id"].as_str(),
                        )
                        .is_err()
                    {
                        tracing::warn!(
                            file_id = %file_id,
                            category = "restore_bookkeeping_failed",
                            "restore done on the server; its local record failed, a snapshot will repair it"
                        );
                        if self.db.request_resnapshot().is_err() {
                            tracing::warn!(
                                file_id = %file_id,
                                category = "resnapshot_request_failed",
                                "restore done on the server; a snapshot could not be requested"
                            );
                        }
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    self.restore_version_checked(file_id, version_id).await?;
                }
                Ok(OpDone::Remove { release: None })
            }
            OperationKind::UploadVersion | OperationKind::UploadFile => {
                self.upload_version(op, Some(claimed), sync_root, post_complete_errors)
                    .await
            }
        }
    }
}

/// Fix-all 2, item 17: the server answered a rename or move for good, so asking again does not
/// change it: a refusal of permission (403), or any other 4xx but the ones that wait or sign in again (401, 408, 425,
/// 429) and the 409s that pass by themselves (`MoveConflict::is_final`). A move refused here because it would leave
/// other people's items without a key is final too. A network failure, a 5xx and a lock are not: they are retried, and
/// the row keeps the name the window gave it.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(super) fn is_final_refusal(class: OperationFailureClass, error: &anyhow::Error) -> bool {
    if let Some(refused) = engine_cause::<crate::api_client::MoveConflictRefused>(error) {
        return refused.conflict.is_final();
    }
    class == OperationFailureClass::Permission
        || engine_cause::<crate::owner_keys::MoveNeedsAdoption>(error).is_some()
        || error_http_status(error)
            .is_some_and(|status| (400..500).contains(&status) && !matches!(status, 401 | 408 | 425 | 429))
}

/// LD-0113: the server's words when `error` is its refusal of a change of a protected folder
/// (`409 protected_folder`); `None` for any other error.
fn protected_folder_refusal(error: &anyhow::Error) -> Option<String> {
    engine_cause::<crate::api_client::ProtectedFolderRefused>(error).map(|refused| refused.message.clone())
}

/// What [`EngineBridge::settle`] recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Settled {
    /// A folder's create landed: the changes in that folder may be due now.
    FolderLanded,
    /// An upload landed: a later save of the same file may be due now.
    UploadLanded,
    /// Anything else, recorded.
    Recorded,
    /// The op moved since its claim: nothing was recorded.
    Moved,
}

/// w36: one op, or one item, a queue step is sending ([`EngineBridge::begin_op`], [`EngineBridge::begin_item`]);
/// dropping it lets the next step take it again.
/// mac-247: process-wide: a save sends its own upload at once from its own bridge while the runner's loop has another,
/// and the two must never both send one op.
static IN_FLIGHT: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));

pub(super) struct InFlight {
    key: String,
}

impl InFlight {
    fn begin(key: String) -> Option<Self> {
        let mut in_flight = IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner());
        // Built only when the key was free: a guard that is dropped takes the key away, and locks this again.
        in_flight.insert(key.clone()).then(|| Self { key })
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.key);
    }
}

/// How often a step with work in flight looks whether it must stop.
const STEP_POLL: Duration = Duration::from_millis(100);
/// How often a step looks for changes queued since it began.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// How long a step sends before it lists the changes again whose backoff may have run out.
const LIST_AGAIN_FOR_RETRIES: Duration = Duration::from_secs(30);
/// What a stop leaves the requests in flight: a third of the runner's own window (`GRACEFUL_ABORT_TIMEOUT`, 3 s).
const STOP_GRACE: Duration = Duration::from_secs(1);

/// Which changes one step takes.
#[derive(Debug, Clone, Copy)]
enum StepScope<'a> {
    Everything,
    /// All but the backup's own uploads.
    Changes,
    File(&'a str),
}

impl StepScope<'_> {
    fn takes(self, op: &PendingOperation) -> bool {
        match self {
            StepScope::Everything => true,
            StepScope::Changes => !is_backup_op(op),
            StepScope::File(file_id) => op.file_id.as_deref() == Some(file_id),
        }
    }
}

/// The step's time: the second its caller named, moved on by what the step took. A step can run for hours.
struct StepClock {
    began_at: i64,
    began: std::time::Instant,
}

impl StepClock {
    fn new(now: i64) -> Self {
        Self {
            began_at: now,
            began: std::time::Instant::now(),
        }
    }

    fn now(&self) -> i64 {
        let took = i64::try_from(self.began.elapsed().as_secs()).unwrap_or(i64::MAX);
        self.began_at.saturating_add(took)
    }

    /// The time a later look at the queue asks at: one second more than [`Self::now`], for the part of its second that
    /// `began_at` left out. A save queued while the step sent another is due from its own, later, second; asked at
    /// `began_at` it waited for the next tick, half a minute (drive-complete win-04). Never behind the present; a
    /// retry time may be met up to a second early.
    fn present(&self) -> i64 {
        self.now().saturating_add(1)
    }
}

/// A claimed change on its way into a lane. The guards keep every other step off it, and off its item.
struct ClaimedJob {
    claimed: ClaimedOp,
    _guards: (InFlight, Option<InFlight>),
}

/// What a lane gives back.
struct SentOp {
    op_id: String,
    outcome: TransferLoopOutcome,
    settled: anyhow::Result<Settled>,
}
