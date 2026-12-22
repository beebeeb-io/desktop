//! `lifecycle` — the `EngineBridge` impl for construction, accessors, the pass loop and its operation dispatch, split out of `engine_bridge.rs`.

use super::send_lanes::{SendQueue, Start, StepTurn};
use super::*;

impl EngineBridge {
    /// Build a bridge with its own private, never-flipped stop flag. Correct
    /// for the one-shot bridges Tauri IPC commands build over the app-local
    /// state DB (restore version, set pin, resolve conflict, …) — those are
    /// each a fresh, independent unit of work, not the long-running engine
    /// loop `EngineRunner` owns, so there is nothing external that should
    /// ever ask THIS instance to stop mid-call.
    pub fn new(identity: &'static crate::identity::EngineIdentity, db: Arc<StateDb>, api: Arc<ApiClient>) -> Self {
        Self::new_with_stop_flag(identity, db, api, Arc::new(AtomicBool::new(false)))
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
            thumbnails_pending: std::sync::Mutex::new(HashSet::new()),
            request_rows: std::sync::Mutex::new(HashSet::new()),
            request_keys: std::sync::Mutex::new(None),
            failed_snapshots: std::sync::atomic::AtomicU32::new(0),
            newly_held: Default::default(),
            resume: crate::runner::ResumeTicket::default(),
            backup_api: std::sync::OnceLock::new(),
            chain_after: crate::write_token::ChainAfter::Any,
            applied_ahead: Default::default(),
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

    /// Share the account's resume and pass requests (spec D11; review P2). [`crate::runner`]'s `run` passes the same
    /// ticket it serves in [`Self::reconcile_then_resume`].
    pub fn with_resume(mut self, resume: crate::runner::ResumeTicket) -> Self {
        self.resume = resume;
        self
    }

    /// Review P2 (task 1888): a release asked for a pass that no committed pass has served yet. A released change may
    /// be a ghost folder's create the pass has not seen; sent now, it would make a folder the server already has a
    /// second time (anti-goal 1). The next successful tick runs the pass.
    ///
    /// While one is owed only a save of a file the server has is started. Never on a Mac: its engine start runs the pass.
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

    /// LD-0105 W2: the database for a range session's identity recorder, which outlives one call.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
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
            crate::state_db::tree_holds_a_file(&sync_root.join(rel))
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
            let Some(file_id) = op.file_id.as_deref() else {
                continue;
            };
            let Some(metadata) = op
                .metadata_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            else {
                continue;
            };
            let shared = ["shared_root_id", "share_id"].iter().any(|field| {
                metadata
                    .get(*field)
                    .is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
            });
            let sealed = metadata
                .get("name_encrypted")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|sealed| sealed.starts_with('{'));
            if let Some(sealed) = sealed
                && !shared
                && !name_opens(master_key, file_id, sealed)
            {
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
        let mut due = self.db.list_due_operations(at)?;
        due.retain(|op| scope.takes(op));
        Ok(due)
    }

    /// One queue step: sends the due changes, several at once ([`SendQueue`] decides which), until nothing is left that
    /// it could send. It looks at the queue again while it runs, so a save, or files added while a large one goes up,
    /// do not wait for the next step.
    async fn process_due(
        &self,
        sync_root: &Path,
        now: i64,
        scope: StepScope<'_>,
    ) -> anyhow::Result<TransferLoopOutcome> {
        use futures_util::StreamExt;
        let mut outcome = TransferLoopOutcome::default();
        #[cfg(target_os = "windows")]
        if !self.is_stopping() {
            crate::windows_cf::upload_finalization::retry(&self.db, sync_root);
        }
        let mut turn = match scope {
            StepScope::File(_) => None,
            StepScope::Everything | StepScope::Changes => match StepTurn::take(self.queue_key()) {
                Some(turn) => Some(turn),
                None => return Ok(outcome),
            },
        };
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
        // Ops that moved under their attempt: this step does not take them a second time.
        let mut moved: HashSet<String> = HashSet::new();
        // Nothing more is started: the account was refused for a while, or the queue could not be written.
        let mut closed = false;
        let mut failed: Option<anyhow::Error> = None;
        let mut stopping_since: Option<tokio::time::Instant> = None;
        loop {
            while !closed && !self.is_stopping() {
                let started = queue.start_next(&self.db, self.a_pass_is_owed(), &mut |op| {
                    self.start_op(op, &clock, &mut outcome)
                });
                match started {
                    Ok(Some(job)) => lanes.push(self.send_one(job, sync_root, &clock)),
                    Ok(None) => break,
                    Err(error) => {
                        closed = true;
                        failed.get_or_insert(error);
                    }
                }
            }
            let may_list = !closed && !self.is_stopping() && !self.a_pass_is_owed();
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
                        closed |= one.refused_for_now;
                        outcome.absorb(one);
                        match settled {
                            Ok(Settled::FolderLanded | Settled::UploadLanded) => list_again = true,
                            Ok(Settled::Recorded) => {}
                            Ok(Settled::Moved) => {
                                moved.insert(op_id);
                            }
                            Err(error) => {
                                closed = true;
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
                    let mut new = self.db.operations_queued_since(&known)?;
                    known.extend(new.iter().map(|op| op.op_id.clone()));
                    new.retain(|op| {
                        scope.takes(op) && op.next_retry_at <= clock.present() && op.attempts < op.max_attempts
                    });
                    queue.append(&self.db, new)?;
                }
                // A change that failed in this step waits out its backoff; a step that a large file keeps open for
                // hours takes it again when it is due.
                list_again |= queue.has_room() && listed_at.elapsed() >= LIST_AGAIN_FOR_RETRIES;
            }
            // A list of a long queue is not free: at most a twentieth of the step's time goes to reading it.
            let spaced = listed_at.elapsed() >= LOOK_EVERY.max(list_cost * 20);
            if may_list && list_again && (lanes.is_empty() || (spaced && queue.has_room())) {
                list_again = false;
                listed_at = tokio::time::Instant::now();
                let mut due = self.list_due(scope, clock.present())?;
                due.retain(|op| !moved.contains(&op.op_id));
                queue.replace(&self.db, due)?;
                list_cost = listed_at.elapsed();
            }
        }
        match failed {
            Some(error) => Err(error),
            None => Ok(outcome),
        }
    }

    /// Take one due change for this step: the two guards, the row as it is now, and its claim.
    fn start_op(
        &self,
        op: &mut PendingOperation,
        clock: &StepClock,
        outcome: &mut TransferLoopOutcome,
    ) -> anyhow::Result<Start<ClaimedJob>> {
        // w36: another step is sending this op; that attempt records its outcome.
        let Some(op_guard) = self.begin_op(&op.op_id) else {
            return Ok(Start::Skip);
        };
        // Read again under the guard: the list may be minutes old, and another step may have sent this op since and
        // recorded a failure. Its backoff holds here too.
        match self.db.get_operation(&op.op_id)? {
            Some(fresh) if fresh.next_retry_at <= clock.present() => *op = fresh,
            _ => return Ok(Start::Skip),
        }
        let item_guard = match op.file_id.as_deref() {
            Some(file_id) => match self.begin_item(file_id) {
                Some(guard) => Some(guard),
                None => return Ok(Start::Busy),
            },
            None => None,
        };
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
            ClaimOutcome::Gone | ClaimOutcome::Wait => return Ok(Start::Skip),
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
            Err(error) if !completed && protected_folder_refusal(&error).is_some() => {
                if !self.db.finish_claimed(&op.op_id, &claimed.claim_id, None)? {
                    log_queue_state_moved(&op.op_id, "protected");
                    return Ok(Settled::Moved);
                }
                let words = protected_folder_refusal(&error).unwrap_or_default();
                self.restore_after_protected_refusal(&op, sync_root, &words);
                // The Files window moved the row when it queued the op; the server will never have the change.
                #[cfg(target_os = "macos")]
                self.put_back_a_refused_rename(&op, outcome);
                outcome.invalidated_item_ids.extend(op.file_id.clone());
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
                outcome.account_refused |= finder_write && is_curable_refusal(&error);
                // m-11: a recorded completion is never paused (a busy database reads as
                // `Locked`), because a paused op is not listed again.
                let stage = if completed {
                    AttemptState::Completed
                } else if !finder_write {
                    AttemptState::Upload
                } else if finder_write_failure_is_transient(class, &error) {
                    AttemptState::FinderWriteTransient
                } else {
                    AttemptState::FinderWriteFinal
                };
                // Fix-all 2, item 17 (a Mac): a rename or move the server refused for good. Its row was moved by
                // the Files window when the op was queued, and it holds against the server's rows until the op is
                // gone or put back: the old place comes back here, with the file under a folder's new name.
                #[cfg(target_os = "macos")]
                let refused_rename = !completed
                    && is_final_refusal(class, &error)
                    // mac-276: a 404 before the item's create has landed is "not yet": retried, never put back.
                    && !(error_http_status(&error) == Some(404) && self.create_not_landed(&op));
                match failed_attempt_rule(class, stage) {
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
                        #[cfg(target_os = "macos")]
                        if refused_rename {
                            self.put_back_a_refused_rename(&op, outcome);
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
                        } else {
                            count
                        };
                        // §8.6 rule 6 and §8.4: a recorded completion, and a File Provider
                        // write whose failure waiting cures, keep retrying on the normal
                        // backoff and never use up their attempts.
                        let uses_up_attempts = count == AttemptCount::UsesUp;
                        let attempts = next_attempt_count(op.attempts, op.max_attempts, count);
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
                        let next_retry_at = now.saturating_add(retry_delay_seconds(attempts));
                        if !self.db.record_attempt_claimed(
                            &op.op_id,
                            &claimed.claim_id,
                            attempts,
                            next_retry_at,
                            Some(&error.to_string()),
                        )? {
                            log_queue_state_moved(&op.op_id, "attempt");
                            return Ok(Settled::Moved);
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
                        // given up, is not coming: the old place is the server's.
                        #[cfg(target_os = "macos")]
                        if refused_rename || (uses_up_attempts && attempts >= op.max_attempts) {
                            self.put_back_a_refused_rename(&op, outcome);
                        }
                        outcome.retried_op_ids.push(op.op_id);
                    }
                }
            }
        }
        Ok(Settled::Recorded)
    }

    /// mac-276: the item (or its folder) of `op` still has a create waiting in the queue.
    #[cfg(target_os = "macos")]
    fn create_not_landed(&self, op: &PendingOperation) -> bool {
        let Some(file_id) = op.file_id.as_deref() else {
            return false;
        };
        self.db
            .has_queued_create_for(file_id, op.parent_id.as_deref())
            .unwrap_or(false)
    }

    /// Fix-all 2, item 17 (a Mac): `op` is a rename or move of the Files window that the server will never have (it
    /// refused it for good, or the attempts are used up). The window moved the row when it queued the op, so the old
    /// place is put back here (`StateDb::revert_app_rename`: the row and a folder's descendants, the change logged
    /// for Finder, the hold on the row let go), and the item is signalled by the caller's `invalidated_item_ids`.
    /// The op stays in the queue for the words the window has for a change that was not sent. Never a Windows rename.
    #[cfg(target_os = "macos")]
    fn put_back_a_refused_rename(&self, op: &PendingOperation, outcome: &mut TransferLoopOutcome) {
        if !matches!(op.kind, OperationKind::RenameFile | OperationKind::MoveFile) {
            return;
        }
        match self.db.revert_app_rename(op) {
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
    /// now. A rename or move of the root (always a folder) left its row at the server's path (a folder
    /// row is re-keyed only by the pull), where the placeholder is minted again; on macOS the item's
    /// signal makes Finder read the server's name back.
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
        match op.kind {
            OperationKind::PinTree => Ok(OpDone::Remove { release: None }),
            OperationKind::HydrateFile => {
                let file_id = op
                    .file_id
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("hydrate operation missing file_id"))?;
                let dest = if let Some(target_path) = op.target_path.as_deref() {
                    local_file_path_under_sync_root(sync_root, target_path)?
                } else if let Some(entry) = self.db.get_file(file_id)? {
                    local_file_path_under_sync_root(sync_root, &entry.path)?
                } else {
                    return Err(anyhow::anyhow!("hydrate operation target missing from state").into());
                };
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
                self.api
                    .create_folder(name, op.parent_id.as_deref(), op.file_id.as_deref())
                    .await?;
                Ok(OpDone::Remove { release: None })
            }
            OperationKind::MoveFile | OperationKind::RenameFile => {
                let file_id = op
                    .file_id
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("metadata operation missing file_id"))?;
                // A19: a move out of a shared folder adopts every foreign item
                // it takes with it (folders included) before the server hears
                // of the move; otherwise the move is refused with the reason.
                // The source side is the op's `vacated_parent_id`: a local
                // rename already moved the row, so reading it would see the
                // destination (P1-2).
                let metadata = operation_metadata(op)?;
                if op.kind == OperationKind::MoveFile {
                    self.adopt_foreign_subtree(
                        file_id,
                        metadata["vacated_parent_id"].as_str(),
                        op.parent_id.as_deref(),
                    )
                    .await?;
                }
                // The queued name, sealed again when the item's record moved on since it was queued:
                // on the record the server holds now, which another device may have moved.
                let name = match metadata["name_encrypted"].as_str() {
                    Some(queued) => Some(self.queued_name_on_the_served_record(file_id, queued).await?),
                    None => None,
                };
                let name = name.as_deref();
                // Spec §7.2 (final review): a rename leaves the parent alone; a move names its
                // target, the top level (no parent) included.
                let parent = match op.kind {
                    OperationKind::MoveFile => crate::api_client::ParentChange::to(op.parent_id.as_deref()),
                    _ => crate::api_client::ParentChange::Unchanged,
                };
                self.api.update_metadata(file_id, name, parent).await?;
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
                self.api.trash_file(file_id).await?;
                if let Some(entry) = activity_entry {
                    record_moved_to_trash_activity(self.db.as_ref(), file_id, &entry.path, now)?;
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
                self.api.restore_file(file_id).await?;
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

/// Fix-all 2, item 17 (a Mac): the server answered the Files window's rename or move for good, so asking again does not
/// change it: a refusal of permission (403), or any other 4xx but the ones that wait or sign in again (401, 408, 425,
/// 429). A network failure, a 5xx and a lock are not: they are retried, and the row keeps the name the window gave it.
#[cfg(target_os = "macos")]
fn is_final_refusal(class: OperationFailureClass, error: &anyhow::Error) -> bool {
    class == OperationFailureClass::Permission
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
        in_flight.insert(key.clone()).then_some(Self { key })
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
    /// All but the backup's uploads (every backup op carries its folder's key).
    Changes,
    File(&'a str),
}

impl StepScope<'_> {
    fn takes(self, op: &PendingOperation) -> bool {
        match self {
            StepScope::Everything => true,
            StepScope::Changes => op.backup_source_key.is_none(),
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
