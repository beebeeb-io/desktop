//! Repair and turn off of File Explorer, the speed test, the support bundle, the controls that are not drawn, and the
//! reads that wait for their pane, against the fake engine of `drive_settings_tests`. Every name is invented.

use std::sync::atomic::AtomicBool;

use super::*;

/// What the fake OS was asked (a `fn` cannot capture, so the record is a static: these tests run one at a time on it).
static SHOWN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static DRAFTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static DRAFT_OPENS: AtomicBool = AtomicBool::new(true);
static OS_LOCK: Mutex<()> = Mutex::new(());

fn fake_os() -> Os {
    Os {
        reveal: |path| {
            SHOWN.lock().unwrap().push(path.to_path_buf());
            true
        },
        open_draft: |url| {
            DRAFTS.lock().unwrap().push(url.to_string());
            DRAFT_OPENS.load(Ordering::SeqCst)
        },
    }
}

fn saved() -> SavedBundle {
    SavedBundle {
        path: PathBuf::from("somewhere/beebeeb-support-bundle-1.json"),
        file_name: "beebeeb-support-bundle-1.json".into(),
        folder: "Downloads",
        bytes: 4096,
        log_lines: 12,
    }
}

fn latency() -> Option<SpeedFigure> {
    Some(SpeedFigure::Latency {
        answered: 5,
        of: 5,
        min_ms: 18,
        median_ms: 24,
        max_ms: 41,
    })
}

fn throughput(mbps: f64) -> Option<SpeedFigure> {
    Some(SpeedFigure::Throughput {
        rounds_ok: 3,
        of: 3,
        mbps,
        bytes: 30_000_000,
    })
}

/// Nothing is read at launch: only the pane that opens reads, and Insights reads the file list once.
#[test]
fn nothing_is_read_at_launch_and_a_pane_reads_once_when_it_opens() {
    let fake = account();
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default()));
    settle(&mut source);
    assert_eq!(
        fake.in_usage.passes.load(Ordering::SeqCst),
        0,
        "no read of Beebeeb at launch"
    );
    assert_eq!(
        fake.after_read.passes.load(Ordering::SeqCst),
        0,
        "no read of the local state at launch"
    );
    source.opened(Pane::Insights);
    settle(&mut source);
    assert_eq!(fake.in_usage.passes.load(Ordering::SeqCst), 1, "one read of the use");
    assert_eq!(
        fake.after_read.passes.load(Ordering::SeqCst),
        1,
        "one pass over the file list, not two"
    );
    source.opened(Pane::Sync);
    source.opened(Pane::Sync);
    settle(&mut source);
    assert_eq!(
        fake.after_read.passes.load(Ordering::SeqCst),
        2,
        "the Sync pane reads the sizes once, and opening it again while fresh asks nothing"
    );
    source.keep_opened();
    source.keep_opened();
    settle(&mut source);
    source.keep_opened();
    settle(&mut source);
    assert_eq!(
        fake.after_read.passes.load(Ordering::SeqCst),
        3,
        "the folder tree is read when Keep on this PC opens, once while it is fresh"
    );
}

#[test]
fn a_repair_runs_under_the_session_of_the_press_and_says_where_it_ended() {
    let fake = account();
    let mut source = source(&fake, Arc::default());
    let session = DriveEngine::session(&*fake);
    source.repair();
    assert_eq!(source.sync().repair, Repair::Running, "Repairing... at once");
    settle(&mut source);
    assert_eq!(source.sync().repair, Repair::Idle);
    assert_eq!(*fake.explorer_calls.lock().unwrap(), [("repair", session)]);

    *fake.explorer_answer.lock().unwrap() = Err(ExplorerChangeRefused::Failed);
    source.repair();
    settle(&mut source);
    assert_eq!(
        source.sync().repair,
        Repair::Failed,
        "Windows refused: the notice, nothing to undo"
    );
    assert_eq!(source.take_toast(), None);

    // Another sign-in's session is no one's to repair for.
    *fake.explorer_answer.lock().unwrap() = Err(ExplorerChangeRefused::NotSignedIn);
    source.repair();
    settle(&mut source);
    assert_eq!(source.sync().repair, Repair::Idle);
    assert_eq!(source.take_toast(), Some(ExplorerChangeRefused::NotSignedIn.words()));
}

#[test]
fn turn_off_is_asked_of_the_engine_and_a_refusal_while_changes_wait_is_said() {
    let fake = account();
    let mut source = source(&fake, Arc::default());
    let session = DriveEngine::session(&*fake);
    source.turn_off_explorer();
    settle(&mut source);
    assert_eq!(*fake.explorer_calls.lock().unwrap(), [("turn off", session)]);
    assert_eq!(source.take_toast(), None);

    *fake.explorer_answer.lock().unwrap() = Err(ExplorerChangeRefused::ChangesWait);
    source.turn_off_explorer();
    settle(&mut source);
    assert_eq!(source.take_toast(), Some(ExplorerChangeRefused::ChangesWait.words()));
}

#[test]
fn a_speed_test_runs_its_three_steps_and_draws_what_was_measured() {
    let fake = account();
    *fake.speed_answers.lock().unwrap() = vec![latency(), throughput(35.2), throughput(94.0)];
    let mut source = source(&fake, Arc::default());
    assert_eq!(source.bandwidth().test, SpeedTest::Idle, "never run");
    source.run_speed_test();
    assert!(source.bandwidth().test.running(), "running as soon as it is pressed");
    settle(&mut source);
    assert_eq!(
        *fake.speed_asked.lock().unwrap(),
        [SpeedStep::Latency, SpeedStep::Upload, SpeedStep::Download]
    );
    let SpeedTest::Done(steps, line) = source.bandwidth().test else {
        panic!("the test finished: {:?}", source.bandwidth().test);
    };
    assert_eq!(steps[0], Step::Done("24".into(), "ms".into(), "18 to 41 ms".into()));
    assert_eq!(
        steps[1],
        Step::Done("35.2".into(), "Mbps".into(), "3 of 3 \u{b7} 30 MB".into())
    );
    assert_eq!(
        steps[2],
        Step::Done("94.0".into(), "Mbps".into(), "3 of 3 \u{b7} 30 MB".into())
    );
    assert!(line.contains("moved 60 MB"), "{line}");
}

#[test]
fn a_speed_test_that_cannot_reach_beebeeb_names_the_step() {
    let fake = account();
    let mut source = source(&fake, Arc::default());
    source.run_speed_test();
    settle(&mut source);
    assert_eq!(
        source.bandwidth().test,
        SpeedTest::Failed(
            "Beebeeb didn't answer any of the 5 pings. Check your internet connection and try again.".into()
        )
    );
    assert_eq!(
        *fake.speed_asked.lock().unwrap(),
        [SpeedStep::Latency],
        "no later step runs"
    );
}

#[test]
fn a_speed_test_landing_after_the_account_changed_is_dropped() {
    let fake = account();
    *fake.speed_answers.lock().unwrap() = vec![latency(), throughput(35.2), throughput(94.0)];
    let mut source = source(&fake, Arc::default());
    source.run_speed_test();
    // Another account is signed in before the next frame: nothing of the earlier test is drawn for it.
    *fake.account.lock().unwrap() = Some("other@beebeeb.io".into());
    fake.session.fetch_add(1, Ordering::SeqCst);
    settle(&mut source);
    assert_eq!(source.bandwidth().test, SpeedTest::Idle);
}

#[test]
fn the_speed_test_button_is_off_in_the_test_build() {
    const {
        assert!(!SPEED_TEST_ON);
    }
    let source = EngineDriveSettings::new(account(), Arc::new(FakePlatform::default()));
    assert!(!source.shows(Control::SpeedTest));
    // Only Windows detects a metered network (`power::network_metered`): elsewhere the switch would do nothing.
    assert_eq!(
        source.shows(Control::SyncOnMetered),
        !cfg!(target_os = "macos"),
        "the switch is drawn where the engine's tick honours the setting"
    );
    assert!(!source.shows(Control::StatusOnFiles), "nothing honours it: no switch");
}

#[test]
fn a_press_on_the_metered_switch_goes_to_the_engine_and_a_refusal_says_so() {
    // The fake engine has no settings file behind it: the engine says no, and the press says so.
    let mut source = source(&account(), Arc::default());
    source.set_sync_on_metered(true);
    settle(&mut source);
    assert_eq!(source.take_toast(), Some(METERED_FAILED));
}

#[test]
fn an_export_saves_shows_and_opens_a_draft_that_names_the_file_only() {
    let _one_at_a_time = OS_LOCK.lock().unwrap();
    SHOWN.lock().unwrap().clear();
    DRAFTS.lock().unwrap().clear();
    DRAFT_OPENS.store(true, Ordering::SeqCst);
    let fake = account();
    *fake.bundle_answer.lock().unwrap() = Ok(saved());
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default())).with_os(fake_os());
    source.opened(Pane::Diagnostics);
    assert_eq!(
        source.diagnostics().bundle,
        Bundle::None,
        "showing the page exports nothing"
    );
    source.export_bundle();
    settle(&mut source);
    assert_eq!(
        source.diagnostics().bundle,
        Bundle::Saved {
            folder: "Downloads".into(),
            file: "beebeeb-support-bundle-1.json".into(),
            draft_opened: true,
            path: PathBuf::from("somewhere/beebeeb-support-bundle-1.json"),
        }
    );
    assert_eq!(SHOWN.lock().unwrap().len(), 1);
    let drafts = DRAFTS.lock().unwrap();
    assert_eq!(drafts.len(), 1);
    assert!(drafts[0].starts_with("mailto:support@beebeeb.io?"), "{}", drafts[0]);
    assert!(drafts[0].contains("beebeeb-support-bundle-1.json"));
    assert!(!drafts[0].contains("somewhere"), "never the folder");
}

#[test]
fn an_export_that_cannot_save_says_why_in_a_fixed_sentence_and_no_draft_opens() {
    let _one_at_a_time = OS_LOCK.lock().unwrap();
    DRAFTS.lock().unwrap().clear();
    let fake = account();
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default())).with_os(fake_os());
    source.export_bundle();
    settle(&mut source);
    assert_eq!(
        source.diagnostics().bundle,
        Bundle::Failed(BundleRefused::NoQueue.words().to_string())
    );
    assert!(DRAFTS.lock().unwrap().is_empty());
}

#[test]
fn a_draft_is_percent_encoded() {
    assert_eq!(tools::percent("a b&c"), "a%20b%26c");
    assert!(tools::draft_for("x.json").contains("x.json"));
}

/// Item 14: a draft the email app opens and the message "Copy message" copies are one text, so a person with no email
/// account (or with webmail) writes the same email.
#[test]
fn the_mailto_draft_and_the_copied_message_are_the_same_text() {
    for (topic, file) in [
        (tools::Topic::Problem, Some("beebeeb-support-bundle-1765800000.json")),
        (tools::Topic::Problem, None),
        (tools::Topic::Help, None),
    ] {
        let message = tools::support_message(topic, file);
        let draft = message.mailto();
        assert!(draft.starts_with("mailto:support@beebeeb.io?subject="), "{draft}");
        let url = url::Url::parse(&draft).expect("a mailto address");
        let field = |name: &str| url.query_pairs().find(|(n, _)| n == name).map(|(_, v)| v.into_owned()).unwrap();
        assert_eq!(field("subject"), message.subject);
        assert_eq!(field("body").replace("\r\n", "\n"), message.body);
        assert_eq!(
            message.plain(),
            format!("Subject: {}\n\n{}", field("subject"), field("body").replace("\r\n", "\n")),
            "the copied message is the draft's subject and body"
        );
    }
}

#[test]
fn the_message_holds_the_versions_and_the_line_that_asks_for_the_file_and_nothing_secret() {
    let system = tools::system_facts();
    let build = crate::engine_host::settings::version_words();
    let message = tools::support_message(tools::Topic::Problem, Some("beebeeb-support-bundle-1765800000.json"));
    assert_eq!(message.subject, "Problem with Beebeeb");
    assert!(message.body.contains(&build), "{}", message.body);
    assert!(message.body.contains(&system.os) && message.body.contains(&system.os_version), "{}", message.body);
    assert!(message.body.contains(&system.arch), "{}", message.body);
    assert!(
        message.body.contains("[Attach the file beebeeb-support-bundle-1765800000.json from your Downloads folder"),
        "{}",
        message.body
    );
    // The file's own name, never the folder it is in.
    let home = std::env::var("HOME").unwrap_or_default();
    assert!(home.is_empty() || !message.plain().contains(&home));
    assert!(!message.plain().contains("/Users") && !message.plain().contains('@'), "{}", message.plain());
    // A question is not a problem: no bundle, so no line about one.
    let help = tools::support_message(tools::Topic::Help, None);
    assert_eq!(help.subject, "Help with Beebeeb");
    assert!(!help.body.contains("Attach") && help.body.contains(&build), "{}", help.body);
}

#[test]
fn what_the_window_hands_the_bundle_names_the_build_and_the_system_in_plain_words() {
    use beebeeb_engine::app::support_bundle_api::plain_word;
    let facts = tools::host_facts();
    for word in [
        &facts.app.version,
        &facts.app.channel,
        &facts.system.os,
        &facts.system.os_version,
        &facts.system.arch,
    ] {
        assert_eq!(plain_word(word), *word, "{word:?} is not a plain word");
    }
    assert_eq!(facts.app.version, crate::engine_host::settings::version_words());
    assert!(["stable", "beta", "alpha", "none"].contains(&facts.app.channel.as_str()), "{}", facts.app.channel);
    assert!(!facts.system.os_version.is_empty() && facts.system.os_version != "unknown", "{}", facts.system.os_version);
    #[cfg(target_os = "macos")]
    {
        assert_eq!(facts.system.os, "macOS");
        assert!(facts.finder.is_some(), "a Mac has a Finder setup to say");
    }
    #[cfg(not(target_os = "macos"))]
    assert!(facts.finder.is_none());
    if let Some(commit) = &facts.app.commit {
        assert!(commit.len() <= 14 && plain_word(commit) == *commit, "{commit}");
    }
}

/// The press hands the engine the facts (the build, the system, the log), and the file's size and lines are said once.
#[test]
fn an_export_hands_the_engine_the_facts_to_put_in_the_file() {
    let _one_at_a_time = OS_LOCK.lock().unwrap();
    DRAFTS.lock().unwrap().clear();
    let fake = account();
    *fake.bundle_answer.lock().unwrap() = Ok(saved());
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default())).with_os(fake_os());
    source.opened(Pane::Diagnostics);
    source.export_bundle();
    assert_eq!(source.diagnostics().bundle, Bundle::Saving, "the press says so at once");
    settle(&mut source);
    let hosts = fake.bundle_hosts.lock().unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].app.version, crate::engine_host::settings::version_words());
    assert_eq!(hosts[0].system.os_version, tools::system_facts().os_version);
}

/// A press that cannot be asked (the vault is locked) is a failure in words, not a dialog that waits for ever.
#[test]
fn a_press_with_no_one_signed_in_ends_as_a_failure_in_words() {
    let fake = account();
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default())).with_os(fake_os());
    source.opened(Pane::Diagnostics);
    settle(&mut source);
    *fake.account.lock().unwrap() = None;
    fake.session.fetch_add(1, Ordering::SeqCst);
    source.export_bundle();
    assert_eq!(source.take_toast(), Some(CHANGE_LOCKED));
    assert!(fake.bundle_hosts.lock().unwrap().is_empty(), "nothing was asked of the engine");
}

/// A dialog that opens fresh forgets an earlier export, unless one is still out.
#[test]
fn a_fresh_report_forgets_an_earlier_export_but_not_one_that_is_out() {
    let _one_at_a_time = OS_LOCK.lock().unwrap();
    let fake = account();
    *fake.bundle_answer.lock().unwrap() = Ok(saved());
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default())).with_os(fake_os());
    source.opened(Pane::Diagnostics);
    source.export_bundle();
    settle(&mut source);
    assert!(matches!(source.diagnostics().bundle, Bundle::Saved { .. }));
    source.forget_bundle();
    assert_eq!(source.diagnostics().bundle, Bundle::None);
    source.export_bundle();
    assert_eq!(source.diagnostics().bundle, Bundle::Saving);
    source.forget_bundle();
    assert_eq!(source.diagnostics().bundle, Bundle::Saving, "one that is out is not forgotten");
    settle(&mut source);
}

/// Ported from the 0.8.x `a_second_test_is_refused_while_one_runs_and_the_slot_frees_when_it_ends`: one test at a
/// time. A press while a test runs starts nothing (the engine is asked for the three steps once), and the slot is
/// free again when the test has ended.
#[test]
fn speed_single_flight_a_second_press_while_one_runs_starts_nothing_and_the_slot_frees_at_the_end() {
    let fake = account();
    *fake.speed_answers.lock().unwrap() = vec![
        latency(),
        throughput(35.2),
        throughput(94.0),
        latency(),
        throughput(40.0),
        throughput(50.0),
    ];
    let mut source = source(&fake, Arc::default());
    source.run_speed_test();
    // The state only moves on a pump, so this press arrives while the first test is still the running one.
    source.run_speed_test();
    source.run_speed_test();
    assert_eq!(
        source.take_toast(),
        None,
        "a refused press is not an error: it says nothing"
    );
    settle(&mut source);
    assert_eq!(
        *fake.speed_asked.lock().unwrap(),
        [SpeedStep::Latency, SpeedStep::Upload, SpeedStep::Download],
        "three presses, one test: the engine was asked for three steps, not nine"
    );
    assert!(
        matches!(source.bandwidth().test, SpeedTest::Done(..)),
        "the first test finished"
    );
    // The slot is free: a press after the end runs a new test.
    source.run_speed_test();
    assert!(source.bandwidth().test.running(), "a finished test frees the slot");
    settle(&mut source);
    assert_eq!(
        fake.speed_asked.lock().unwrap().len(),
        6,
        "the second test asked for its own three steps"
    );
}

/// Ported from the 0.8.x `the_command_takes_the_slot_before_it_sends_anything`: the press shows "running" in the same
/// call that starts the engine's steps, before any answer is read, so no later press can start a second test in the
/// gap. Read as behaviour: right after the press, and before the pump takes a single report, the test runs.
#[test]
fn speed_single_flight_the_press_takes_the_slot_before_any_step_answers() {
    let fake = account();
    *fake.speed_answers.lock().unwrap() = vec![latency(), throughput(35.2), throughput(94.0)];
    let mut source = source(&fake, Arc::default());
    assert_eq!(source.bandwidth().test, SpeedTest::Idle);
    source.run_speed_test();
    assert!(source.bandwidth().test.running(), "taken in the press itself");
    assert_eq!(source.take_toast(), None);
    settle(&mut source);
}
