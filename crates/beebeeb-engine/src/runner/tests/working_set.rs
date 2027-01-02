//! working_set tests split out of runner.rs.

use super::*;

// Task 1697 review fix (T3): the per-tick signal merge decision. RED-first:
// written against the pass-through stub and seen failing (it returned an
// empty batch for non-empty inputs) before the merge landed.
#[test]
fn tick1697_working_set_signal_merges_local_and_remote_into_one_signal() {
    // Local only: unchanged reason, ids pass through.
    let (reason, ids) = tick_working_set_signal(&["f-1".to_string()], &[]);
    assert_eq!(reason, "operations_applied");
    assert_eq!(ids, vec!["f-1".to_string()]);
    // Remote only: the ingestion side is named.
    let (reason, ids) = tick_working_set_signal(&[], &["r-1".to_string()]);
    assert_eq!(reason, "remote_changes_applied");
    assert_eq!(ids, vec!["r-1".to_string()]);
    // Mixed tick: ONE signal with the UNION, never two signals.
    let (reason, ids) = tick_working_set_signal(
        &["f-1".to_string(), "f-2".to_string()],
        &["r-1".to_string(), "f-2".to_string()],
    );
    assert_eq!(reason, "operations_applied+remote_changes_applied");
    assert_eq!(
        ids,
        vec!["f-1".to_string(), "f-2".to_string(), "r-1".to_string()],
        "the union dedupes while preserving first-seen order"
    );
    // Nothing changed: same shape as before the fix (empty batch; the macOS
    // signal path no-ops on it but still runs its log sweep).
    let (reason, ids) = tick_working_set_signal(&[], &[]);
    assert_eq!(reason, "operations_applied");
    assert!(ids.is_empty());
}

// Task 9 fix round 1 (item B): a working-set signal that meets a busy bridge gate is owed to the next
// tick. The signal is the daemon's ONLY replica-refresh channel, so a dropped one would leave Finder
// stale until some later tick happened to change a materialized parent.
/// Task 2190 (the lead's condition): a decision's working-set signal that was not delivered is
/// carried by the next tick's signal, through the same debt: taken once, kept while the gate is
/// busy, paid when delivered. Both tick-side signal sites take it first.
#[test]
fn task_2190_a_commands_undelivered_signal_is_carried_by_the_next_tick() {
    owe_working_set_signal(&["parked".to_string()]);
    owe_working_set_signal(&["parked".to_string(), "copy".to_string()]);
    // The list is one for the whole process, and other tests owe to it at the same time: only this test's ids count.
    let own = |ids: &[String]| -> Vec<String> {
        let mine = |id: &&String| ["parked", "copy", "tick"].contains(&id.as_str());
        ids.iter().filter(mine).cloned().collect()
    };
    let mut owed = OwedWorkingSetSignal::default();
    owed.take_command_debt();
    assert_eq!(
        own(&owed.merged_with(&[])),
        vec!["parked".to_string(), "copy".to_string()],
        "the next tick signals them"
    );
    owed.take_command_debt();
    let merged = owed.merged_with(&["tick".to_string()]);
    assert_eq!(
        own(&merged),
        vec!["parked".to_string(), "copy".to_string(), "tick".to_string()],
        "taken once"
    );
    owed.record(true, merged);
    assert!(owed.is_owing(), "a busy gate keeps them owed");
    let merged = owed.merged_with(&[]);
    owed.record(false, merged);
    assert!(!owed.is_owing(), "delivered: paid");

    // A Windows checkout is CRLF (core.autocrlf), as the other source-text pins here allow for.
    let source = include_str!("../../runner.rs").replace("\r\n", "\n");
    let body = |name: &str| {
        let from = source.find(&format!("fn {name}(")).expect(name);
        &source[from..from + source[from..].find("\n}\n").expect("the end of the fn")]
    };
    assert!(body("signal_working_set_owing").contains("owed.take_command_debt();"));
    assert!(body("signal_the_owed_debt").contains("owed_working_set_signal.take_command_debt();"));
}

#[test]
fn a_dropped_working_set_signal_is_owed_to_the_next_tick_and_a_delivered_one_clears_the_debt() {
    let mut owed = OwedWorkingSetSignal::default();
    assert_eq!(
        owed.merged_with(&[]),
        Vec::<String>::new(),
        "nothing owed, nothing to signal"
    );
    // The first tick's signal was dropped on a busy gate.
    owed.record(true, vec!["a".to_string(), "b".to_string()]);
    // A quiet next tick still signals: the owed ids make the batch non-empty, which is what keeps
    // `should_signal_working_set` from skipping it.
    assert_eq!(owed.merged_with(&[]), vec!["a".to_string(), "b".to_string()]);
    // A busy next tick adds its own ids to the debt, first-seen order, no duplicates.
    let merged = owed.merged_with(&["b".to_string(), "c".to_string()]);
    assert_eq!(merged, vec!["a".to_string(), "b".to_string(), "c".to_string()]);
    owed.record(true, merged);
    // Delivered: the debt is paid.
    let merged = owed.merged_with(&["d".to_string()]);
    assert_eq!(
        merged,
        vec!["a".to_string(), "b".to_string(), "c".to_string(), "d".to_string()]
    );
    owed.record(false, merged);
    assert_eq!(owed.merged_with(&[]), Vec::<String>::new());
}

/// A gate that stays busy for hours must not make the debt grow without bound: past the cap the debt
/// is one id no row has, which `working_set_signal_needed` treats as an unknown parent and signals.
#[test]
fn the_owed_working_set_signal_is_bounded() {
    let mut owed = OwedWorkingSetSignal::default();
    let many: Vec<String> = (0..OWED_SIGNAL_MAX_IDS + 1).map(|n| format!("f-{n}")).collect();
    owed.record(true, many);
    assert_eq!(
        owed.merged_with(&["x".to_string()]),
        vec![OWED_SIGNAL_UNKNOWN_ID.to_string(), "x".to_string()]
    );
    assert!(
        working_set_signal_needed(&[None], &["folder-1".to_string()]),
        "an unknown parent always signals"
    );
}

/// The rows the startup reconcile reset are owed to the first tick: its signal carries them before
/// that tick's own ids, and once a signal went out the debt is paid. Nothing reset owes nothing.
#[test]
fn the_startup_resets_are_owed_to_the_first_ticks_signal() {
    let mut owed = OwedWorkingSetSignal::owing(vec!["reset-1".to_string(), "reset-2".to_string()]);
    let first = owed.merged_with(&["tick-1".to_string()]);
    assert_eq!(
        first,
        vec!["reset-1".to_string(), "reset-2".to_string(), "tick-1".to_string()]
    );
    owed.record(false, first);
    assert_eq!(owed.merged_with(&[]), Vec::<String>::new(), "paid by the first signal");
    assert_eq!(
        OwedWorkingSetSignal::owing(Vec::new()).merged_with(&[]),
        Vec::<String>::new()
    );
}

/// `run` opens the tick loop's debt with the ids the startup reconcile returned, so a reset reaches
/// the system at the first tick, not at the next unrelated change. `run` needs a real window
/// system, so the wiring is asserted on the source, on every platform.
#[test]
fn the_tick_loop_opens_its_debt_with_the_startup_resets() {
    let source = include_str!("../../runner.rs").replace("\r\n", "\n");
    let start = source
        .find("async fn run(\n    identity: &'static crate::identity::EngineIdentity,\n    app: Host")
        .expect("run exists");
    let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
    let at = |needle: &str| body.find(needle).unwrap_or_else(|| panic!("`run` holds {needle}"));
    assert_eq!(body.matches("OwedWorkingSetSignal::").count(), 1, "one debt");
    assert!(
        at("let reset_item_ids = match db.reconcile_stale_in_flight_on_startup()")
            < at("let mut owed_working_set_signal = OwedWorkingSetSignal::owing(reset_item_ids);"),
        "the debt opens with the reconcile's ids"
    );
}

/// A failed tick pays a pending debt with exactly one signal, and sends none when nothing is owed. The
/// shared gate is held, so the signal meets a busy gate and no real bridge call is made; the count is of
/// the times the bridge was asked.
#[cfg(target_os = "macos")]
#[test]
fn a_failed_tick_pays_a_pending_debt_with_one_signal() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let mut owed = OwedWorkingSetSignal::owing(vec!["reset-1".to_string()]);
    let before = SIGNALS_ASKED.with(|asked| asked.get());
    crate::file_provider_port::with_busy_gate(|| {
        signal_the_owed_debt(&mut owed, &db);
    });
    assert_eq!(SIGNALS_ASKED.with(|asked| asked.get()) - before, 1, "one signal");
    // What a test beside this one owes joins the same debt.
    assert!(owed.ids.contains(&"reset-1".to_string()), "the busy gate dropped it, so it is still owed");
}

#[cfg(target_os = "macos")]
#[test]
fn a_failed_tick_with_nothing_owed_sends_no_signal() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let mut owed = OwedWorkingSetSignal::default();
    let before = SIGNALS_ASKED.with(|asked| asked.get());
    crate::file_provider_port::with_busy_gate(|| {
        signal_the_owed_debt(&mut owed, &db);
    });
    assert_eq!(SIGNALS_ASKED.with(|asked| asked.get()) - before, 0, "no signal");
    assert_eq!(owed.merged_with(&[]), Vec::<String>::new());
}

/// The reconciler's gate is the one `signal_file_provider_working_set` takes: with it held, the signal
/// is DROPPED, and says so (`true`), and the next tick's call carries the ids. No real bridge call is
/// made: a busy gate answers at once, and the test only ever runs calls that hit it busy.
#[cfg(target_os = "macos")]
#[test]
fn a_working_set_signal_that_meets_a_busy_gate_reports_the_drop_and_the_debt_carries_over() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let ids = vec!["f-1".to_string()];
    let mut owed = OwedWorkingSetSignal::default();
    crate::file_provider_port::with_busy_gate(|| {
        assert!(
            signal_file_provider_working_set(&db, "operations_applied", &ids),
            "a busy gate drops the signal, and says so"
        );
        // Nothing to signal is not a drop.
        assert!(!signal_file_provider_working_set(&db, "operations_applied", &[]));
        // The wrapper the tick loop uses: the drop becomes a debt, and the next tick adds to it.
        signal_working_set_owing(&mut owed, &db, "operations_applied", &ids);
        assert_eq!(owed.merged_with(&[]), ids);
        signal_working_set_owing(&mut owed, &db, "remote_changes_applied", &["r-1".to_string()]);
        assert_eq!(
            owed.merged_with(&[]),
            vec!["f-1".to_string(), "r-1".to_string()],
            "still owed, nothing lost"
        );
    });
}

/// The tick loop signals through the owing wrapper only, at seven named sites: revoked shared content, what the refresh
/// of shared items logged (macOS), the tick's remote applies before a step that can take long, the queue step's one
/// signal, a queue step that failed (the tick's remote applies), a failed or paused tick that owes a debt, and the first
/// listing's changes (in the tick, paying the debt like the others). An
/// eighth call fails here, so no signal bypasses the debt. The queue step's two sites are in
/// `queue_step`, which has two callers: the tick, and the send phase's wake while a sign-out's phase is armed
/// (spec 2026-10-10 §6.2), which passes no remote applies. A third caller fails here too. A failed tick reaches
/// the first two sites (they run before the tick, in every iteration) and the sixth; a delivered signal pays the debt.
/// Between ticks, an armed phase's queue step signals as well: at most once a second, and only while the phase is
/// armed, at most a minute.
#[test]
fn every_working_set_signal_in_the_tick_loop_goes_through_the_owed_wrapper() {
    use crate::source_pin::squeeze;
    let source = include_str!("../../runner.rs").replace("\r\n", "\n");
    let production = &source[..source.find("#[cfg(test)]\nmod tests {").expect("the tests follow")];
    assert_eq!(
        production.matches("signal_file_provider_working_set(&db").count(),
        0,
        "the tick loop calls the signal directly"
    );
    assert_eq!(
        production
            .matches("signal_file_provider_working_set(db, reason, &merged)")
            .count(),
        1,
        "only the owing wrapper calls the signal"
    );
    let squeezed = squeeze(production);
    assert_eq!(
        squeezed.matches("signal_working_set_owing(").count() - squeezed.matches("fnsignal_working_set_owing(").count(),
        7,
        "seven call sites"
    );
    for site in [
        "signal_working_set_owing(&mut owed_working_set_signal, &db, \"shared_roots_changed\", &outcome.removed_shared_file_ids)",
        "signal_working_set_owing(&mut owed_working_set_signal, &db, \"shared_items_changed\", &told)",
        "signal_working_set_owing(&mut owed_working_set_signal, &db, \"remote_changes_applied\", &applied)",
        "signal_working_set_owing(owed_working_set_signal, db, reason, &ids)",
        "signal_working_set_owing(owed_working_set_signal, db, \"remote_changes_applied\", applied)",
        "signal_working_set_owing(owed_working_set_signal, db, \"owed_debt\", &[])",
        "signal_working_set_owing(&mut owed_working_set_signal, &db, \"first_listing\", &[])",
    ] {
        assert_eq!(squeezed.matches(&squeeze(site)).count(), 1, "the site {site}");
    }
    // The queue step's two sites are `queue_step`'s; the tick, the phase's wake and (task 2409) a Try again's nudge
    // call it, once each. The two wakes have no remote applies to merge.
    assert_eq!(
        squeezed.matches("queue_step(").count() - squeezed.matches("fnqueue_step(").count(),
        3,
        "the queue step's three callers"
    );
    for (call, count) in [
        (
            "queue_step(&bridge, &sync_root, &db, &mut owed_working_set_signal, &tick.applied_item_ids, &send_phase, &tracker)",
            1,
        ),
        (
            "queue_step(&bridge, &sync_root, &db, &mut owed_working_set_signal, &[], &send_phase, &tracker)",
            2,
        ),
    ] {
        assert_eq!(squeezed.matches(&squeeze(call)).count(), count, "the call {call}");
    }
    // What the pull brought is told before the first backup and before what waits to be sent.
    let told = squeezed.find(&squeeze("std::mem::take(&mut tick.applied_item_ids)")).expect("the tick tells it");
    let backup = squeezed.find(&squeeze("if let Some(sources) = backups_after_pull {")).expect("the first backup");
    let step = squeezed.find(&squeeze("&tick.applied_item_ids, &send_phase")).expect("the queue step");
    assert!(told < backup && backup < step, "before the steps that can take hours");
    // The owed debt's helper is called twice: from the failed tick's arm of `run` and from the paused branch.
    assert_eq!(
        squeezed.matches("signal_the_owed_debt(").count(),
        3,
        "its definition and two calls"
    );
    let start = source
        .find("async fn run(\n    identity: &'static crate::identity::EngineIdentity,\n    app: Host")
        .expect("run exists");
    let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
    let at = |needle: &str| body.find(needle).unwrap_or_else(|| panic!("`run` holds {needle}"));
    let pays = "signal_the_owed_debt(&mut owed_working_set_signal, &db);";
    let paused = at(pays);
    assert!(
        at("if mode.is_paused() {") < paused && paused < at("// Native completion is local work"),
        "in the paused branch"
    );
    let call = body.rfind(pays).unwrap_or_else(|| panic!("`run` holds {pays}"));
    assert!(
        at("\"sync tick failed\"") < call && call < at("refresh_status_ui_snapshot(&db, RunMode::Running, true)"),
        "in the failed tick's arm"
    );
}

/// U35: the phase's wake runs the tick's own queue step (`queue_step`) with no remote applies, at most once a
/// second, never while paused or disarmed, and never the remote tick, a sweep or the shared-root refresh. The queue
/// step notes what each attempt met while a phase is armed, so the tick's attempts count too, and it pays the
/// working-set signal, so the phase adds no signal site.
#[test]
fn the_send_phase_runs_the_queue_step_alone() {
    use crate::source_pin::squeeze;
    let start = std::time::Instant::now();
    let mut last = None;
    let mut runs = 0;
    for tenth in 0..=600u64 {
        let now = start + std::time::Duration::from_millis(tenth * 100);
        if phase_step_due(true, RunMode::Running, last, now) {
            runs += 1;
            last = Some(now);
        }
    }
    assert!((60..=61).contains(&runs), "{runs} runs in 60 s");
    assert!(!phase_step_due(true, RunMode::Paused, None, start), "not while paused");
    assert!(
        !phase_step_due(false, RunMode::Running, None, start),
        "never once disarmed"
    );
    let source = include_str!("../../runner.rs").replace("\r\n", "\n");
    let arm = &source[source.find("Wake::Phase => {").expect("the phase's arm")..];
    let arm = &arm[..arm.find("\n            }\n").unwrap()];
    assert!(
        squeeze(arm).contains(&squeeze(
            "queue_step(&bridge, &sync_root, &db, &mut owed_working_set_signal, &[], &send_phase, &tracker)"
        )),
        "the arm runs the tick's queue step, with no remote applies:\n{arm}"
    );
    for denied in [
        "process_due_operations(",
        "signal_working_set_owing(",
        "sync_tick_outcome(",
        "refresh_shared_roots(",
        "sweep_",
        "backup_scheduler.tick(",
    ] {
        assert!(!arm.contains(denied), "{denied} in the arm");
    }
    let step = &source[source.find("async fn queue_step(").expect("the queue step")..];
    let step = &step[..step.find("\n}\n").unwrap()];
    assert!(
        squeeze(step).contains("ifsend_phase.is_armed(){send_phase.note(&outcome);}"),
        "every attempt is noted while a phase is armed:\n{step}"
    );
    let tick =
        &source[source.find("Wake::Tick => {").expect("the tick's arm")..source.find("Wake::Phase => {").unwrap()];
    assert!(
        squeeze(tick).contains(&squeeze(
            "queue_step(&bridge, &sync_root, &db, &mut owed_working_set_signal, &tick.applied_item_ids, &send_phase, &tracker)"
        )),
        "the tick's queue step is the same one, so the tick's attempts count too"
    );
    // No precondition on the wake. `select!` reads one when it starts waiting, so an arm disabled then stays
    // disabled until another arm fires: up to a 30 s tick.
    let wait = &source[source.find("async fn next_wake(").expect("next_wake")..];
    let wait = &wait[..wait.find("\n}\n").unwrap()];
    assert!(
        wait.contains("_ = send_phase.wake.notified() => Wake::Phase,"),
        "{wait}"
    );
    assert!(
        !wait.contains(", if "),
        "no arm of the wait has a precondition:\n{wait}"
    );
    // §6.2: the arm skips its step while sync is paused, as the tick does: it reads the runner's own pause flag.
    assert!(
            squeeze(arm).contains(&squeeze(
                "phase_step_due(send_phase.is_armed(), RunMode::of_flag(sync_paused.load(Ordering::Relaxed)), last_phase_run, now)"
            )),
            "the arm reads the pause flag the tick reads:\n{arm}"
        );
    // §6.1 condition 3: the phase reads the link monitor that this runner's requests write.
    let start = source
        .find("async fn run(\n    identity: &'static crate::identity::EngineIdentity,\n    app: Host")
        .expect("run exists");
    let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
    assert_eq!(
        body.matches("send_phase.attach(link.clone());").count(),
        1,
        "run attaches its link monitor to the phase's link"
    );
}

/// U35: a phase armed while the runner already waits between ticks wakes it at once, not at its next tick 30 s
/// on. On tokio's paused clock: time moves only when every task waits, and then straight to the next timer, so no
/// real time passes and a loaded machine cannot flake the bound. With a precondition on the wake, the only timers
/// left are the 1 s timeout and the 30 s tick, so the clock moves to the timeout and the test is red at once.
#[tokio::test(start_paused = true)]
async fn a_phase_armed_while_the_runner_waits_wakes_it_at_once() {
    let send_phase = Arc::new(SendPhaseLink::default());
    let (_keep_open, mut cancel) = oneshot::channel::<()>();
    let mut tick = tokio::time::interval(TICK_INTERVAL);
    assert_eq!(
        next_wake(
            &mut cancel,
            &mut tick,
            &send_phase,
            &crate::transfer_progress::TransferBoard::new(),
            None
        )
        .await,
        Wake::Tick,
        "an interval's first tick is at once"
    );
    let waiter = {
        let send_phase = send_phase.clone();
        tokio::spawn(async move {
            next_wake(
                &mut cancel,
                &mut tick,
                &send_phase,
                &crate::transfer_progress::TransferBoard::new(),
                None,
            )
            .await
        })
    };
    // Paused clock: the waiter runs first and starts waiting, then the clock moves 50 ms. It now waits, 29.95 s
    // from its next tick.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let armed_at = tokio::time::Instant::now();
    send_phase.arm();
    let woke = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("woken within a second of the arm, not at the next tick");
    assert_eq!(woke.unwrap(), Wake::Phase);
    assert!(armed_at.elapsed() < Duration::from_secs(1));
}

/// U46's chain, link by link: what an attempt met reaches the phase's signals, signals add up within a phase, and
/// arming a new phase forgets the last one's.
#[test]
fn an_attempts_refusal_reaches_the_phase_signals() {
    use crate::engine_bridge::TransferLoopOutcome;
    let link = SendPhaseLink::default();
    link.arm();
    assert_eq!(link.signals(), AttemptSignals::default());
    link.note(&TransferLoopOutcome {
        account_refused: true,
        ..Default::default()
    });
    assert_eq!(
        link.signals(),
        AttemptSignals {
            account_refused: true,
            ..Default::default()
        }
    );
    link.note(&TransferLoopOutcome {
        link_failed: true,
        ..Default::default()
    });
    assert_eq!(
        link.signals(),
        AttemptSignals {
            account_refused: true,
            link_failed: true,
            session_refused: false
        },
        "they add up"
    );
    link.note(&TransferLoopOutcome {
        session_refused: true,
        ..Default::default()
    });
    assert!(link.signals().session_refused);
    link.arm();
    assert_eq!(
        link.signals(),
        AttemptSignals::default(),
        "a new phase starts with none"
    );
}

// Task 1697: the retired `file-provider-invalidate` Tauri event and its
// payload builder are gone — the only replica-refresh channel is the
// working-set signal (see `signal_file_provider_working_set`). The pure
// decision core for that signal is tested in `file_provider_port`.

// macOS-only like the signal path it mirrors (the runtime call sites above are gated with
// `signal_file_provider_working_set`).
#[test]
#[cfg(target_os = "macos")]
fn signal_file_provider_working_set_decision_gates_on_changed_items() {
    // Mirrors file_provider_port::should_signal_working_set so a runner
    // change that bypasses the gate fails here too.
    assert!(crate::file_provider_port::should_signal_working_set(&[
        "f-1".to_string()
    ]));
    assert!(!crate::file_provider_port::should_signal_working_set(&[]));
}

// Task 1697 audit P0 item 4: working-set signals filtered to changes
// whose old-or-new parent is materialized. RED-first: written against the
// unmodified working-set signal path and seen failing (the pure fn did
// not exist) before it landed.

#[test]
fn working_set_signal_filter_skips_batches_with_no_materialized_parent() {
    assert!(
        !working_set_signal_needed(
            &[Some("folder-9".into()), Some("folder-8".into())],
            &["folder-1".into()]
        ),
        "no changed parent is materialized: no signal"
    );
    assert!(
        working_set_signal_needed(&[Some("folder-1".into())], &["folder-1".into()]),
        "a materialized parent changed: signal"
    );
    assert!(
        working_set_signal_needed(
            &[Some("folder-9".into()), Some("folder-1".into())],
            &["folder-1".into()]
        ),
        "ANY changed parent materialized: signal"
    );
}

#[test]
fn working_set_signal_filter_fails_open_when_the_set_is_unknown() {
    assert!(
        working_set_signal_needed(&[Some("folder-9".into())], &[]),
        "an untracked materialized set = the whole dataset (fail open)"
    );
    assert!(!working_set_signal_needed(&[], &[]), "an empty batch never signals");
}

#[test]
fn working_set_signal_filter_always_signals_root_and_unknown_parents() {
    let materialized = vec!["folder-1".to_string()];
    assert!(
        working_set_signal_needed(
            &[Some("NSFileProviderRootContainerItemIdentifier".into())],
            &materialized
        ),
        "the single root container is always materialized"
    );
    assert!(working_set_signal_needed(&[Some("__fp_root__".into())], &materialized));
    assert!(
        working_set_signal_needed(&[None], &materialized),
        "unknown parent (a deletion whose row is gone) fails open"
    );
    assert!(
        !working_set_signal_needed(&[Some("namespace:my_files".into())], &materialized),
        "1701: synthetic namespace ids are no longer a Finder surface — they are not materialized parents"
    );
}

/// What is directly in "Shared with me" has no parent, and the folder has no row: a change of it signals, also when
/// the materialized set does not name the folder. What is deeper follows its real folder.
#[test]
fn a_change_directly_in_shared_with_me_signals_without_the_folder_in_the_set() {
    use crate::state_db::{FileEntry, FileStatus, ItemKind, Namespace};
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    for (id, path, parent, kind) in [
        ("share", "Shared with me/Notes", None, ItemKind::Folder),
        ("inside", "Shared with me/Notes/a.txt", Some("share"), ItemKind::File),
    ] {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 0,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: parent.map(str::to_string),
            item_kind: kind.clone(),
        };
        db.upsert_file_with_contract(&entry, |contract| {
            contract.item_kind = kind;
            contract.parent_id = parent.map(str::to_string);
            contract.namespace = Namespace::SharedWithMe;
        })
        .unwrap();
    }
    let materialized = vec!["folder-1".to_string()];
    let needed = |id: &str| {
        let tip = db.fp_change_tip().unwrap();
        let parents = db.fp_signal_parents(&[id.to_string()], tip).unwrap();
        working_set_signal_needed(&parents, &materialized)
    };
    assert!(needed("share"), "directly in the folder");
    assert!(needed(crate::state_db::fp_shared::FP_SHARED_WITH_ME), "the folder itself has no row");
    assert!(!needed("inside"), "in a shared folder Finder never listed");
}

/// Task 2409: Try again's nudge wakes a runner that waits between ticks at once, as an arm does (on tokio's paused
/// clock, so a loaded machine cannot flake the bound).
#[tokio::test(start_paused = true)]
async fn a_nudge_while_the_runner_waits_wakes_it_at_once() {
    let send_phase = Arc::new(SendPhaseLink::default());
    let (_keep_open, mut cancel) = oneshot::channel::<()>();
    let mut tick = tokio::time::interval(TICK_INTERVAL);
    assert_eq!(
        next_wake(
            &mut cancel,
            &mut tick,
            &send_phase,
            &crate::transfer_progress::TransferBoard::new(),
            None
        )
        .await,
        Wake::Tick
    );
    let waiter = {
        let send_phase = send_phase.clone();
        tokio::spawn(async move {
            next_wake(
                &mut cancel,
                &mut tick,
                &send_phase,
                &crate::transfer_progress::TransferBoard::new(),
                None,
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    send_phase.nudge();
    let woke = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("woken within a second of the nudge, not at the next tick");
    assert_eq!(woke.unwrap(), Wake::Nudge);
}

/// Task 2409 (self-review): a nudge within the second after the last nudge step waits out the rest of that second;
/// it is never dropped (a second Try again would otherwise sit until the next tick). Outside it, the step runs now.
#[test]
fn a_nudge_inside_the_rate_limit_waits_out_the_second() {
    let t0 = std::time::Instant::now();
    assert_eq!(nudge_wait(None, t0), None, "the first nudge runs at once");
    assert_eq!(
        nudge_wait(Some(t0), t0 + Duration::from_millis(300)),
        Some(Duration::from_millis(700))
    );
    assert_eq!(nudge_wait(Some(t0), t0 + Duration::from_secs(1)), None);
    assert_eq!(nudge_wait(Some(t0), t0 + Duration::from_secs(5)), None);
}

/// Task 2409: the nudge's arm runs the queue step alone (no pull, no sweeps), at most once a second, never while
/// paused, and never before this run's first pass (D11b), as the phase's arm does. A nudge inside the second is
/// deferred (asked again once the second is out), never dropped.
#[test]
fn the_nudge_runs_the_queue_step_alone_and_waits_for_the_first_pass() {
    use crate::source_pin::squeeze;
    let source = include_str!("../../runner.rs").replace("\r\n", "\n");
    let arm = &source[source.find("Wake::Nudge => {").expect("the nudge's arm")..];
    let arm = squeeze(&arm[..arm.find("\n            }\n").unwrap()]);
    let deferred = arm
            .find(&squeeze(
                "if !mode.is_paused() && let Some(wait) = nudge_wait(last_nudge_run, now) { let link = Arc::clone(&send_phase); tokio::spawn(async move { tokio::time::sleep(wait).await; link.nudge(); }); continue; }",
            ))
            .unwrap_or_else(|| panic!("a nudge inside the second is asked again, not dropped:\n{arm}"));
    let due = arm
        .find(&squeeze("phase_step_due(true, mode, last_nudge_run, now)"))
        .unwrap_or_else(|| panic!("the arm reads the pause flag and its own last run:\n{arm}"));
    assert!(deferred < due, "{arm}");
    let first_pass = arm
        .find(&squeeze(
            "#[cfg(not(target_os = \"macos\"))] if !reconciled_this_run { continue; }",
        ))
        .unwrap_or_else(|| panic!("the arm waits for the first pass:\n{arm}"));
    let step = arm
        .find(&squeeze(
            "queue_step(&bridge, &sync_root, &db, &mut owed_working_set_signal, &[], &send_phase, &tracker)",
        ))
        .unwrap_or_else(|| panic!("the arm runs the queue step:\n{arm}"));
    assert!(due < step && first_pass < step, "{arm}");
    for denied in [
        "sync_tick_outcome(",
        "refresh_shared_roots(",
        "sweep_",
        "backup_scheduler.tick(",
    ] {
        assert!(!arm.contains(denied), "{denied} in the arm");
    }
    let wait = &source[source.find("async fn next_wake(").expect("next_wake")..];
    let wait = &wait[..wait.find("\n}\n").unwrap()];
    assert!(
        wait.contains("_ = send_phase.nudge.notified() => Wake::Nudge,"),
        "{wait}"
    );
}

/// w31: Try again on a first file list that failed wakes a runner that waits between ticks at once, for a whole
/// tick (the pull), not at its next tick up to 30 s on (tokio's paused clock, as above).
#[tokio::test(start_paused = true)]
async fn w31_a_pull_asked_while_the_runner_waits_wakes_it_for_a_whole_tick_at_once() {
    let send_phase = Arc::new(SendPhaseLink::default());
    let board = crate::transfer_progress::TransferBoard::new();
    let (_keep_open, mut cancel) = oneshot::channel::<()>();
    let mut tick = tokio::time::interval(TICK_INTERVAL);
    assert_eq!(
        next_wake(&mut cancel, &mut tick, &send_phase, &board, None).await,
        Wake::Tick
    );
    let waiter = {
        let (send_phase, board) = (send_phase.clone(), board.clone());
        tokio::spawn(async move { next_wake(&mut cancel, &mut tick, &send_phase, &board, None).await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    board.ask_pull_now();
    let woke = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("woken within a second of the ask, not at the next tick");
    assert_eq!(woke.unwrap(), Wake::Tick);
}

/// Fix-all 2 (04-first-sync): while the first list has not come, the loop wakes at the end of the wait a failure left
/// (2 s on the first rung), not at the next 30 s tick; without a wait it is the tick (tokio's paused clock, as above).
#[tokio::test(start_paused = true)]
async fn fa2_the_loop_wakes_at_the_end_of_a_first_lists_wait_not_at_the_next_tick() {
    let send_phase = Arc::new(SendPhaseLink::default());
    let board = crate::transfer_progress::TransferBoard::new();
    let (_keep_open, mut cancel) = oneshot::channel::<()>();
    let mut tick = tokio::time::interval(TICK_INTERVAL);
    assert_eq!(
        next_wake(&mut cancel, &mut tick, &send_phase, &board, None).await,
        Wake::Tick,
        "an interval's first tick is at once"
    );

    let started = tokio::time::Instant::now();
    let retry_at = started + Duration::from_secs(2);
    assert_eq!(
        next_wake(&mut cancel, &mut tick, &send_phase, &board, Some(retry_at)).await,
        Wake::Tick
    );
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(2),
        "the end of the wait, not the 30 s tick"
    );

    let started = tokio::time::Instant::now();
    assert_eq!(
        next_wake(&mut cancel, &mut tick, &send_phase, &board, None).await,
        Wake::Tick
    );
    assert_eq!(
        started.elapsed(),
        TICK_INTERVAL - Duration::from_secs(2),
        "with no wait it is the tick"
    );
}

/// Fix-all 2: a Try again wakes the loop at once and leaves the ask for the tick to answer: the board says a person
/// asked, once, and a plain pull ask (Sync anyway, a Trash restore) says nothing of it.
#[tokio::test(start_paused = true)]
async fn fa2_a_try_again_wakes_the_loop_at_once_and_the_tick_finds_the_ask() {
    let send_phase = Arc::new(SendPhaseLink::default());
    let board = crate::transfer_progress::TransferBoard::new();
    let (_keep_open, mut cancel) = oneshot::channel::<()>();
    let mut tick = tokio::time::interval(TICK_INTERVAL);
    assert_eq!(
        next_wake(&mut cancel, &mut tick, &send_phase, &board, None).await,
        Wake::Tick
    );
    let waiter = {
        let (send_phase, board) = (send_phase.clone(), board.clone());
        tokio::spawn(async move { next_wake(&mut cancel, &mut tick, &send_phase, &board, None).await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!board.take_retry_asked(), "nobody asked yet");
    board.ask_retry_now();
    let woke = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("woken within a second of the ask, not at the next tick");
    assert_eq!(woke.unwrap(), Wake::Tick);
    assert!(board.take_retry_asked(), "the tick finds that a person asked");
    assert!(!board.take_retry_asked(), "and answers it once");

    board.ask_pull_now();
    assert!(
        !board.take_retry_asked(),
        "a pull asked for by something else is no person's Try again"
    );
}

/// Fix-all 2: where the loop reads its Try again, its fresh start and the wait that wakes it: before the pull, in the
/// tick's arm and before the loop (the loop's wiring is asserted on the source, as its neighbours are).
#[test]
fn fa2_the_loop_answers_a_try_again_before_the_pull_and_wakes_for_the_wait() {
    use crate::source_pin::squeeze;
    let source = include_str!("../../runner.rs").replace("\r\n", "\n");
    let source = &source[..source.find("#[cfg(test)]\nmod tests").unwrap()];
    let run = &source[source.find("async fn run(").expect("run")..];
    let arm = &run[run.find("Wake::Tick => {").expect("the tick's arm")..];
    let arm = squeeze(arm);

    let answered = arm
        .find(&squeeze(
            "crate::first_list_retry::on_tick_wake(&transfers, &db, awaiting_first_list);",
        ))
        .unwrap_or_else(|| panic!("the tick's arm answers a Try again:\n{arm}"));
    let pulled = arm.find("sync_tick_outcome(").expect("the pull");
    assert!(answered < pulled, "the wait is lifted before the pull, not after it");

    let run = squeeze(run);
    let fresh = run
        .find(&squeeze(
            "crate::first_list_retry::fresh_start(&db, awaiting_first_list, now_secs());",
        ))
        .expect("a new run starts with no wait");
    let wait = run
        .find(&squeeze(
            "let at_rest = next_wake(&mut cancel, &mut tick, &send_phase, &transfers, retry_at);",
        ))
        .expect("the loop's wait takes the end of the first list's wait");
    assert!(fresh < wait);
    assert!(
        run.contains(&squeeze(
            "let retry_at = if awaiting_first_list { crate::first_list_retry::retry_at(&db, now_secs()) } else { None };"
        )),
        "the deadline is read only while the list is owed"
    );
}

/// Fix-all 2: a tick that returned `Ok` is a good check only when its pull came back: the loop hands the tracker how the
/// pull ended, and no `Ok(())` stands for every tick that returned (the tick that made no pull said "Up to date").
#[test]
fn fa2_a_tick_that_made_no_pull_is_not_handed_to_the_tracker_as_a_good_check() {
    use crate::source_pin::squeeze;
    let source = include_str!("../../runner.rs").replace("\r\n", "\n");
    let source = &source[..source.find("#[cfg(test)]\nmod tests").unwrap()];
    let run = squeeze(&source[source.find("async fn run(").expect("run")..]);
    assert!(
        run.contains(&squeeze("let pull = pull_of(&tick);")),
        "the arm reads how the pull ended"
    );
    assert!(
        run.contains(&squeeze(
            "finish_pulled_tick_payload(&tracker, pull, &link, tick_started_at, &db, &transfers)"
        )),
        "and hands it on"
    );
    assert!(
        !run.contains(&squeeze("finish_tick_payload(&tracker, Ok(()),")),
        "no tick that returned is counted as a good check whatever its pull did"
    );
    assert!(
        run.contains(&squeeze(
            "if !matches!(pull, Pull::Held) { set_telemetry_state(&telemetry, \"idle\"); }"
        )),
        "the heartbeat does not say idle for a tick that checked nothing"
    );
}

// ── Fix-all 2, item 12: a move reaches Finder through both of its folders ──────────────────────────────────────────

/// A file at the top that the Files window moved into a folder Finder never listed. Only the parent the row has NOW was
/// read for the filter, so with another folder materialized the signal was skipped, and the top kept showing the item
/// until the new folder was opened (an in-app Move reached Finder 29 minutes later on a real Mac). The folder it left is
/// read too, here the top itself, which Finder always holds.
#[cfg(target_os = "macos")]
#[test]
fn a_move_from_the_top_into_a_folder_finder_never_listed_is_signalled_through_the_top() {
    use crate::file_provider_port::{Container, FinderCopiesPort, with_port};
    use crate::state_db::{FileEntry, ItemKind, OperationKind, PendingOperation};
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let put = |id: &str, path: &str, kind: ItemKind| {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: kind.clone(),
        };
        db.upsert_file_with_contract(&entry, |contract| contract.item_kind = kind)
            .unwrap();
    };
    put("listed", "listed", ItemKind::Folder);
    put("unlisted", "unlisted", ItemKind::Folder);
    put("file-1", "top.txt", ItemKind::File);
    // Finder lists one folder; the folder the file goes into is not it.
    db.set_materialized_containers(&["listed".to_string()]).unwrap();
    let moved = PendingOperation {
        op_id: "op-1".into(),
        kind: OperationKind::MoveFile,
        file_id: Some("file-1".into()),
        parent_id: Some("unlisted".into()),
        target_path: Some("top.txt".into()),
        metadata_json: Some("{\"local_rename\":true}".into()),
        payload_path: None,
        base_version: None,
        base_object_version_id: None,
        attempts: 0,
        max_attempts: 25,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 0,
        updated_at: 0,
    };
    db.enqueue_app_rename(&moved, "file-1", "top.txt", "unlisted/top.txt", Some("unlisted"))
        .unwrap();

    let port = Arc::new(FinderCopiesPort::default());
    let dropped = with_port(port.clone(), || {
        signal_file_provider_working_set(&db, "operations_applied", &["file-1".to_string()])
    });
    assert!(!dropped, "the gate was free");
    assert_eq!(port.signals(), 1, "the working set is told of the move");
    assert_eq!(
        port.containers(),
        vec![Container::Top],
        "the top it left is told, and the folder Finder never listed is not"
    );
}

/// The signal still filters: a new row in a folder Finder never listed is not told while another folder is listed.
#[cfg(target_os = "macos")]
#[test]
fn a_new_row_in_a_folder_finder_never_listed_is_still_not_signalled() {
    use crate::file_provider_port::{FinderCopiesPort, with_port};
    use crate::state_db::{FileEntry, ItemKind};
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let put = |id: &str, path: &str, kind: ItemKind, parent: Option<&str>| {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: kind.clone(),
        };
        let parent = parent.map(str::to_string);
        db.upsert_file_with_contract(&entry, |contract| {
            contract.item_kind = kind;
            contract.parent_id = parent;
        })
        .unwrap();
    };
    put("listed", "listed", ItemKind::Folder, None);
    put("unlisted", "unlisted", ItemKind::Folder, None);
    put("new-1", "unlisted/new.txt", ItemKind::File, Some("unlisted"));
    db.set_materialized_containers(&["listed".to_string()]).unwrap();
    let port = Arc::new(FinderCopiesPort::default());
    with_port(port.clone(), || {
        assert!(!signal_file_provider_working_set(
            &db,
            "remote_changes_applied",
            &["new-1".to_string()]
        ));
    });
    assert_eq!(port.signals(), 0, "nothing Finder holds changed");
    assert!(port.containers().is_empty());
}

/// A signal macOS did not answer in time is owed to the next tick; one it refused is not asked again.
#[cfg(target_os = "macos")]
#[test]
fn a_working_set_signal_without_an_answer_in_time_is_owed() {
    use crate::file_provider_port::{FileProviderPort, WorkingSetSignalOutcome, with_port};
    use crate::finder_setup::error::{BRIDGE_DOMAIN, FpError, bridge_code};
    struct Answers(i64);
    impl FileProviderPort for Answers {
        fn signal_working_set(&self) -> Result<WorkingSetSignalOutcome, FpError> {
            Err(FpError::new(BRIDGE_DOMAIN, self.0, "x"))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let dropped = |code| {
        with_port(Arc::new(Answers(code)), || {
            signal_file_provider_working_set(&db, "remote_changes_applied", &["file-1".to_string()])
        })
    };
    assert!(dropped(bridge_code::SIGNAL_TIMEOUT), "nobody knows whether it was heard");
    assert!(!dropped(bridge_code::MANAGER_UNAVAILABLE), "refused: not asked every tick");
}
