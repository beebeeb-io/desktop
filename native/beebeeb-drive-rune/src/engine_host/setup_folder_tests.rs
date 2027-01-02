//! The first run's sync folder (contract S2, ruling Q2): no start before a folder is chosen, the engine's rule
//! decides whether a folder may be it, the folder is written once by the start that worked, and never on a
//! refusal. Against the double of the engine handle, and in the window. Every name is invented.

use std::sync::atomic::Ordering;

use super::*;
use crate::frames::global::sync_off::{Refused, SyncOff};
use crate::frames::signin::setup::source::FolderSaid;
use folder::{start_now, Found, PICKER_TITLE};

const PICKED: &str = "/invented/disk/Cloud";

/// A new PC: the settings name no sync folder.
fn new_pc_on(platform: FakePlatform) -> Set {
    let engine = fake();
    *engine.settings_folder.lock().unwrap() = Ok(None);
    set_on(engine, platform)
}

fn new_pc() -> Set {
    new_pc_on(FakePlatform::default())
}

/// The start worker's call, as `LiveEngine::start_sync` makes it.
fn start(set: &Set) -> Option<String> {
    let name = Mutex::new(None);
    start_now(&*set.engine, &name, &set.first_run);
    name.into_inner().unwrap()
}

fn asks(folder: &str, said: Option<FolderSaid>) -> FolderAsk {
    FolderAsk::Ask {
        folder: folder.into(),
        said,
        busy: false,
    }
}

fn started(set: &Set) -> Vec<PathBuf> {
    set.engine.started.lock().unwrap().clone()
}

fn starts_asked(set: &Set) -> usize {
    set.asked.starts.load(Ordering::SeqCst)
}

fn chosen(set: &Set) -> Option<PathBuf> {
    set.first_run.chosen_for(&set.engine.stamp())
}

#[test]
fn the_first_run_asks_for_the_folder_before_the_first_start() {
    // Keeping the suggestion.
    let mut set = new_pc();
    assert_eq!(set.source.folder_ask(), asks(SUGGESTED, None));
    assert_eq!(start(&set), None, "the shell asks for a start as the gate opens");
    assert!(started(&set).is_empty(), "no start before a folder is chosen");
    set.source.keep_folder();
    assert!(
        matches!(set.source.folder_ask(), FolderAsk::Ask { busy: true, .. }),
        "the choice is on its way"
    );
    settle(&mut set, 1);
    assert_eq!(set.source.folder_ask(), FolderAsk::Settled);
    assert_eq!(set.engine.checked.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);
    assert_eq!(starts_asked(&set), 1, "the choice asks for one start");
    assert_eq!(
        start(&set).as_deref(),
        Some("Beebeeb"),
        "the folder's name, for the modal"
    );
    assert_eq!(started(&set), [PathBuf::from(SUGGESTED)]);

    // Picking another folder with the OS's picker.
    let mut set = new_pc();
    set.platform
        .picks
        .lock()
        .unwrap()
        .push_back(Ok(Some(PathBuf::from(PICKED))));
    set.source.choose_folder();
    settle(&mut set, 1);
    assert_eq!(
        set.platform.pick_asks.lock().unwrap().clone(),
        [(PICKER_TITLE.to_string(), PathBuf::from(SUGGESTED))],
        "the picker opens where the suggestion is"
    );
    assert_eq!(set.source.folder_ask(), FolderAsk::Settled);
    assert_eq!(set.engine.checked.lock().unwrap().clone(), [PathBuf::from(PICKED)]);
    assert_eq!(starts_asked(&set), 1);
    start(&set);
    assert_eq!(
        started(&set),
        [PathBuf::from(PICKED)],
        "the picked folder, not the suggestion"
    );
}

#[test]
fn a_folder_the_engine_refuses_is_said_and_never_started_in() {
    for (refused, said) in [
        (SyncFolderRefused::Network, FolderSaid::Network),
        (SyncFolderRefused::System, FolderSaid::System),
        (SyncFolderRefused::Home, FolderSaid::Home),
        (SyncFolderRefused::OwnData, FolderSaid::OwnData),
        (SyncFolderRefused::NotAFolder, FolderSaid::NotAFolder),
        (SyncFolderRefused::AnotherApps, FolderSaid::AnotherApps),
        (SyncFolderRefused::Unreadable, FolderSaid::Unreadable),
        (SyncFolderRefused::NotAFullPath, FolderSaid::NotAFullPath),
    ] {
        let mut set = new_pc();
        *set.engine.rule.lock().unwrap() = Err(refused);
        set.platform
            .picks
            .lock()
            .unwrap()
            .push_back(Ok(Some(PathBuf::from(PICKED))));
        set.source.choose_folder();
        settle(&mut set, 1);
        // The question comes back with the reason and the suggestion; the refused folder is not kept anywhere.
        assert_eq!(set.source.folder_ask(), asks(SUGGESTED, Some(said)), "{refused:?}");
        assert_eq!(chosen(&set), None, "{refused:?}");
        assert_eq!(starts_asked(&set), 0, "{refused:?}");
        start(&set);
        assert!(started(&set).is_empty(), "{refused:?}");
        assert!(set.engine.kept.lock().unwrap().is_empty(), "{refused:?}");
        // The suggestion itself is asked of the rule too (a home folder on a share).
        set.source.keep_folder();
        settle(&mut set, 2);
        assert_eq!(set.source.folder_ask(), asks(SUGGESTED, Some(said)), "{refused:?}");
        assert_eq!(starts_asked(&set), 0, "{refused:?}");
        // Another folder that the rule lets through is taken.
        *set.engine.rule.lock().unwrap() = Ok(());
        set.source.keep_folder();
        settle(&mut set, 3);
        assert_eq!(set.source.folder_ask(), FolderAsk::Settled, "{refused:?}");
        assert_eq!(starts_asked(&set), 1, "{refused:?}");
    }
}

#[test]
fn a_picker_that_is_closed_or_does_not_open_changes_nothing() {
    // Closed without a folder: the question stands as it was.
    let mut set = new_pc();
    set.source.choose_folder();
    settle(&mut set, 1);
    assert_eq!(set.source.folder_ask(), asks(SUGGESTED, None));
    // It did not open (the OS refused; a platform without one): said, and the suggestion can still be used.
    for platform in [FakePlatform::default(), FakePlatform::unbuilt()] {
        let mut set = new_pc_on(platform);
        set.platform
            .picks
            .lock()
            .unwrap()
            .push_back(Err(crate::shell::platform::PlatformError::Os(
                "an invented failure".into(),
            )));
        set.source.choose_folder();
        settle(&mut set, 1);
        assert_eq!(set.source.folder_ask(), asks(SUGGESTED, Some(FolderSaid::NoPicker)));
        assert!(set.engine.checked.lock().unwrap().is_empty());
        assert_eq!((starts_asked(&set), chosen(&set)), (0, None));
        set.source.keep_folder();
        settle(&mut set, 2);
        assert_eq!(set.source.folder_ask(), FolderAsk::Settled);
    }
}

#[test]
fn one_choice_at_a_time() {
    let mut set = new_pc();
    let before = set.source.workers_started();
    let held = set.engine.held.lock().unwrap();
    set.source.keep_folder();
    set.source.keep_folder();
    set.source.choose_folder();
    assert_eq!(set.source.workers_started(), before + 1, "one worker for three presses");
    drop(held);
    settle(&mut set, 1);
    assert_eq!(set.engine.checked.lock().unwrap().len(), 1, "one check");
    assert!(set.platform.pick_asks.lock().unwrap().is_empty(), "no picker beside it");
    assert_eq!(starts_asked(&set), 1);
}

#[test]
fn the_folder_is_persisted_once() {
    let mut set = new_pc();
    set.source.keep_folder();
    settle(&mut set, 1);
    start(&set);
    assert_eq!(set.engine.kept.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);
    assert_eq!(
        set.engine.settings_folder(),
        Ok(Some(PathBuf::from(SUGGESTED))),
        "after Started, the settings name the folder"
    );
    // A second start, with another folder chosen meanwhile: the settings' folder is used and stays.
    set.first_run.choose(set.engine.stamp(), PathBuf::from(PICKED));
    start(&set);
    assert_eq!(started(&set), [PathBuf::from(SUGGESTED), PathBuf::from(SUGGESTED)]);
    assert_eq!(set.engine.kept.lock().unwrap().len(), 1, "written once");

    // Settings that name a folder from the start: nothing is asked, it is started in, nothing is written.
    let set = set_on(fake(), FakePlatform::default());
    assert_eq!(set.source.folder_ask(), FolderAsk::Settled);
    start(&set);
    assert_eq!(started(&set), [PathBuf::from("an-invented-folder")]);
    assert!(set.engine.kept.lock().unwrap().is_empty());

    // A start that was already running, or had no session, writes nothing either.
    for answer in [SyncStart::AlreadyRunning, SyncStart::NoSession] {
        let mut set = new_pc();
        *set.engine.start_answer.lock().unwrap() = Ok(answer);
        set.source.keep_folder();
        settle(&mut set, 1);
        start(&set);
        assert_eq!(started(&set).len(), 1);
        assert!(set.engine.kept.lock().unwrap().is_empty(), "{answer:?}");
    }
}

#[test]
fn the_folder_is_not_persisted_on_a_refusal() {
    for refused in [
        SyncStartRefused::FolderOfAnotherProvider,
        // Another account's data on this PC: the start's own check (the folder rule cannot know it).
        SyncStartRefused::OtherAccountsData,
        SyncStartRefused::FolderUnreadable,
        SyncStartRefused::RegistrationFailed { code: Some(5) },
        SyncStartRefused::Other,
    ] {
        let mut set = new_pc();
        *set.engine.start_answer.lock().unwrap() = Err(refused);
        set.source.keep_folder();
        settle(&mut set, 1);
        start(&set);
        assert_eq!(started(&set), [PathBuf::from(SUGGESTED)], "{refused:?}");
        assert!(set.engine.kept.lock().unwrap().is_empty(), "{refused:?}");
        assert_eq!(set.engine.settings_folder(), Ok(None), "{refused:?}");

        // The step shows the refused start, and another folder can be chosen while none was kept.
        assert!(!set.source.can_choose_again(), "the view does not say refused yet");
        set.engine.set(Start::Refused(refused), EngineExplorer::Unknown);
        assert!(set.source.can_choose_again(), "{refused:?}");
        set.platform
            .picks
            .lock()
            .unwrap()
            .push_back(Ok(Some(PathBuf::from(PICKED))));
        set.source.choose_folder();
        settle(&mut set, 2);
        assert_eq!(chosen(&set), Some(PathBuf::from(PICKED)), "{refused:?}");
        assert_eq!(starts_asked(&set), 2, "the new choice asks for one start");
        *set.engine.start_answer.lock().unwrap() = Ok(SyncStart::Started);
        start(&set);
        assert_eq!(
            set.engine.kept.lock().unwrap().clone(),
            [PathBuf::from(PICKED)],
            "{refused:?}"
        );
        // Sync ran: the folder is settled, whatever a later start says.
        set.engine.set(Start::Running, EngineExplorer::Added);
        set.source.poll();
        set.engine.set(Start::Refused(refused), EngineExplorer::Unknown);
        assert!(!set.source.can_choose_again(), "{refused:?}");
    }
    // A PC whose settings named the folder never offers another one from the first run.
    let set = set_on(fake(), FakePlatform::default());
    set.engine.set(
        Start::Refused(SyncStartRefused::FolderOfAnotherProvider),
        EngineExplorer::Unknown,
    );
    assert!(!set.source.can_choose_again());
}

#[test]
fn the_choice_is_the_accounts_it_holds_over_a_lock_and_is_never_another_accounts() {
    // A lock and an unlock (another session of the same account): the person's choice stands.
    let mut set = new_pc();
    set.platform
        .picks
        .lock()
        .unwrap()
        .push_back(Ok(Some(PathBuf::from(PICKED))));
    set.source.choose_folder();
    settle(&mut set, 1);
    *set.engine.stamp.lock().unwrap() = (session(2), Some(FIRST.to_string()));
    assert_eq!(chosen(&set), Some(PathBuf::from(PICKED)));
    start(&set);
    assert_eq!(started(&set), [PathBuf::from(PICKED)]);

    // Another account: nothing of the first one's choice, and no start while the first run has no folder.
    let mut set = new_pc();
    set.source.keep_folder();
    settle(&mut set, 1);
    assert!(chosen(&set).is_some());
    for other in [Some(SECOND.to_string()), None] {
        *set.engine.stamp.lock().unwrap() = (session(1), other.clone());
        assert_eq!(chosen(&set), None, "{other:?}");
        start(&set);
        assert!(started(&set).is_empty(), "{other:?}");
    }

    // A press in a first run that was made for another session or account sends nothing and says nothing.
    for moved_to in [
        (session(2), Some(FIRST.to_string())),
        (session(1), Some(SECOND.to_string())),
    ] {
        let mut set = new_pc();
        let before = set.source.workers_started();
        *set.engine.stamp.lock().unwrap() = moved_to.clone();
        set.source.keep_folder();
        set.source.choose_folder();
        assert_eq!(
            set.source.workers_started(),
            before,
            "{moved_to:?}: no worker was started"
        );
        assert!(set.engine.checked.lock().unwrap().is_empty(), "{moved_to:?}");
        assert!(set.platform.pick_asks.lock().unwrap().is_empty(), "{moved_to:?}");
        assert_eq!(set.engine.wakes.load(Ordering::SeqCst), 0, "no worker: {moved_to:?}");
        assert_eq!(starts_asked(&set), 0, "{moved_to:?}");
        assert!(!set.first_run.started_for(&set.engine.stamp()), "{moved_to:?}");
        assert_eq!(set.first_run.unsaved_for(&set.engine.stamp()), None, "{moved_to:?}");
        // Control: the right session's press starts one worker.
        *set.engine.stamp.lock().unwrap() = (session(1), Some(FIRST.into()));
        set.source.keep_folder();
        assert_eq!(set.source.workers_started(), before + 1, "{moved_to:?}: control");
        settle(&mut set, 1);
    }
}

/// "Skip setup", then "Open my Beebeeb": nobody chose, so the start takes the suggestion, and only when the
/// engine's rule lets it be the sync folder.
#[test]
fn a_skipped_first_run_starts_in_the_suggestion_only_if_the_rule_lets_it() {
    let set = new_pc();
    set.first_run.end();
    *set.engine.rule.lock().unwrap() = Err(SyncFolderRefused::Network);
    assert_eq!(start(&set), None);
    assert!(started(&set).is_empty() && set.engine.kept.lock().unwrap().is_empty());
    assert_eq!(set.engine.checked.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);
    *set.engine.rule.lock().unwrap() = Ok(());
    start(&set);
    assert_eq!(started(&set), [PathBuf::from(SUGGESTED)]);
    assert_eq!(set.engine.kept.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);

    // A build that wires no first run (no question is ever asked there) starts as it always did.
    let engine = fake();
    *engine.settings_folder.lock().unwrap() = Ok(None);
    *engine.rule.lock().unwrap() = Err(SyncFolderRefused::Home);
    let name = Mutex::new(None);
    start_now(&*engine, &name, &FirstRun::default());
    assert_eq!(engine.started.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);
    assert!(engine.checked.lock().unwrap().is_empty());
}

/// After a refused start: one picker at a time, and one "Try again" at a time.
#[test]
fn a_second_press_while_the_first_is_on_its_way_asks_nothing() {
    let mut set = new_pc();
    set.source.keep_folder();
    settle(&mut set, 1);
    set.engine
        .set(Start::Refused(SyncStartRefused::Other), EngineExplorer::Unknown);
    let held = set.engine.held.lock().unwrap();
    set.platform
        .picks
        .lock()
        .unwrap()
        .push_back(Ok(Some(PathBuf::from(PICKED))));
    set.platform
        .picks
        .lock()
        .unwrap()
        .push_back(Ok(Some(PathBuf::from("/invented/second"))));
    let before = set.source.workers_started();
    set.source.choose_folder();
    set.source.choose_folder();
    assert_eq!(
        set.source.workers_started(),
        before + 1,
        "one picker worker for two presses"
    );
    drop(held);
    settle(&mut set, 2);
    assert_eq!(set.platform.pick_asks.lock().unwrap().len(), 1, "one picker");
    assert_eq!(chosen(&set), Some(PathBuf::from(PICKED)));
    assert_eq!(starts_asked(&set), 2, "the first choice's start, and this one's");
    // Answered: the next press is taken again.
    set.source.choose_folder();
    settle(&mut set, 3);
    assert_eq!(set.platform.pick_asks.lock().unwrap().len(), 2);

    // "Try again" while sync runs asks Windows again and starts nothing: two presses at once are one ask.
    let mut set = set_on(fake(), FakePlatform::default());
    set.engine.set(Start::Running, EngineExplorer::Failed { code: None });
    let before = set.source.workers_started();
    set.source.retry_explorer();
    set.source.retry_explorer();
    assert_eq!(set.source.workers_started(), before + 1, "one worker for two presses");
    settle(&mut set, 1);
    assert_eq!(
        (set.engine.entry_asks.load(Ordering::SeqCst), starts_asked(&set)),
        (1, 0)
    );
    set.source.retry_explorer();
    assert_eq!(
        set.source.workers_started(),
        before + 2,
        "the next press after the answer is taken"
    );
    settle(&mut set, 2);
    assert_eq!(
        (set.engine.entry_asks.load(Ordering::SeqCst), starts_asked(&set)),
        (2, 0)
    );
}

#[test]
fn without_a_first_run_the_start_is_as_before() {
    // No first run due (it ended, or this OS has none) and settings that name no folder: the suggestion, kept.
    let engine = fake();
    *engine.settings_folder.lock().unwrap() = Ok(None);
    *engine.due.lock().unwrap() = Ok(false);
    let set = set_on(engine, FakePlatform::default());
    start(&set);
    assert_eq!(started(&set), [PathBuf::from(SUGGESTED)]);
    assert_eq!(set.engine.kept.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);

    // Settings that do not read: nothing is started, and nothing is asked in the step.
    let engine = fake();
    *engine.settings_folder.lock().unwrap() = Err(SetupRefused::Settings);
    let set = set_on(engine, FakePlatform::default());
    assert_eq!(set.source.folder_ask(), FolderAsk::Settled);
    assert_eq!(start(&set), None);
    assert!(started(&set).is_empty());

    // A folder that could not be written after a start that worked: sync runs, and the next start writes it.
    let mut set = new_pc();
    *set.engine.writes.lock().unwrap() = Err(SetupRefused::Settings);
    set.source.keep_folder();
    settle(&mut set, 1);
    start(&set);
    assert_eq!(started(&set).len(), 1);
    assert!(set.engine.kept.lock().unwrap().is_empty());
    *set.engine.writes.lock().unwrap() = Ok(());
    start(&set);
    assert_eq!(set.engine.kept.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);
}

// ---------------------------------------------------------------------------
// S-006b: the turn between a choice and a start, the folder that was not saved
// ---------------------------------------------------------------------------

/// Wait (at most 10 s) until `done` holds.
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < Duration::from_secs(10), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn refuse_starts(set: &Set) {
    *set.engine.start_answer.lock().unwrap() = Err(SyncStartRefused::RegistrationFailed { code: None });
}

#[test]
fn after_a_lock_a_refused_choice_can_still_be_changed() {
    let mut set = new_pc();
    refuse_starts(&set);
    set.platform
        .picks
        .lock()
        .unwrap()
        .push_back(Ok(Some(PathBuf::from(PICKED))));
    set.source.choose_folder();
    settle(&mut set, 1);
    set.engine.set(
        Start::Refused(SyncStartRefused::RegistrationFailed { code: None }),
        EngineExplorer::Unknown,
    );
    start(&set);
    assert_eq!(started(&set), [PathBuf::from(PICKED)], "the start was refused");
    assert_eq!(set.engine.settings_folder(), Ok(None));
    // The lock and the unlock: a second source on the same first run.
    *set.engine.stamp.lock().unwrap() = (session(2), Some(FIRST.to_string()));
    let mut again = EngineSetupSource::new(
        set.engine.clone(),
        hooks(&set.asked, set.platform.clone(), set.first_run.clone()),
    );
    wait_until("the second source did not read the folder", || {
        again.poll();
        again.can_choose_again()
    });
    set.platform
        .picks
        .lock()
        .unwrap()
        .push_back(Ok(Some(PathBuf::from("/invented/second"))));
    let asked = set.platform.pick_asks.lock().unwrap().len();
    again.choose_folder();
    wait_until("the picker was not asked", || {
        set.platform.pick_asks.lock().unwrap().len() == asked + 1
    });
}

#[test]
fn a_start_is_held_back_while_a_folder_is_being_chosen_and_asked_once_it_ends() {
    let mut set = new_pc();
    refuse_starts(&set);
    set.first_run.choose(set.engine.stamp(), PathBuf::from(PICKED));
    // Control: with nothing being chosen, a start is made in the chosen folder.
    start(&set);
    assert_eq!(started(&set), [PathBuf::from(PICKED)], "control");
    *set.engine.rule.lock().unwrap() = Err(SyncFolderRefused::System);
    let before = starts_asked(&set);
    let held = set.engine.held.lock().unwrap();
    set.source.keep_folder();
    wait_until("the choice did not begin", || set.first_run.turn().choosers.len() == 1);
    start(&set);
    assert_eq!(started(&set).len(), 1, "no start while a folder is being chosen");
    let other = (session(1), Some(SECOND.to_string()));
    assert!(
        set.first_run.starting(&other).is_some(),
        "a start of another account is not held back"
    );
    drop(held);
    settle(&mut set, 1);
    assert_eq!(
        starts_asked(&set),
        before + 1,
        "the held back start is asked once the choice ends"
    );
}

#[test]
fn a_choice_waits_for_a_start_and_is_not_made_after_one_that_worked() {
    let mut set = new_pc();
    set.first_run.choose(set.engine.stamp(), PathBuf::from(PICKED));
    let hold = set.engine.start_held.lock().unwrap();
    let (engine, first_run) = (set.engine.clone(), set.first_run.clone());
    let starter = std::thread::spawn(move || {
        let name = Mutex::new(None);
        start_now(&*engine, &name, &first_run);
    });
    wait_until("the start did not begin", || set.first_run.turn().starting == 1);
    set.platform
        .picks
        .lock()
        .unwrap()
        .push_back(Ok(Some(PathBuf::from("/invented/second"))));
    set.source.choose_folder();
    wait_until("the choice did not wait", || set.first_run.choosers_waiting() == 1);
    assert!(
        set.platform.pick_asks.lock().unwrap().is_empty(),
        "the picker was not asked"
    );
    drop(hold);
    starter.join().unwrap();
    settle(&mut set, 1);
    assert_eq!(set.source.folder_ask(), FolderAsk::AlreadySyncs);
    assert!(
        set.platform.pick_asks.lock().unwrap().is_empty(),
        "the picker was never asked"
    );
    assert_eq!(chosen(&set), Some(PathBuf::from(PICKED)), "the choice is unchanged");
    assert_eq!(started(&set), [PathBuf::from(PICKED)]);
}

#[test]
fn another_folder_is_not_offered_once_a_start_worked() {
    let mut set = new_pc();
    set.source.keep_folder();
    settle(&mut set, 1);
    let refused = Start::Refused(SyncStartRefused::RegistrationFailed { code: None });
    set.engine.set(refused, EngineExplorer::Unknown);
    assert!(set.source.can_choose_again(), "control: no start worked");
    start(&set);
    set.engine.set(refused, EngineExplorer::Unknown);
    assert!(!set.source.can_choose_again(), "a start worked for this account");
}

#[test]
fn a_folder_that_could_not_be_saved_is_said_and_try_again_saves_it() {
    let mut set = new_pc();
    *set.engine.writes.lock().unwrap() = Err(SetupRefused::Settings);
    set.source.keep_folder();
    settle(&mut set, 1);
    start(&set);
    assert!(!set.source.folder_unsaved(), "sync does not run in the view yet");
    set.engine.set(Start::Running, EngineExplorer::Added);
    assert!(set.source.folder_unsaved());
    set.source.save_folder();
    settle(&mut set, 2);
    assert!(set.source.folder_unsaved(), "the write failed again");
    for off in [
        Start::NotAsked,
        Start::Refused(SyncStartRefused::RegistrationFailed { code: None }),
    ] {
        set.engine.set(off, EngineExplorer::Unknown);
        assert!(!set.source.folder_unsaved(), "{off:?}");
    }
    set.engine.set(Start::Running, EngineExplorer::Added);
    assert!(set.source.folder_unsaved());
    *set.engine.writes.lock().unwrap() = Ok(());
    set.source.save_folder();
    assert!(settle(&mut set, 3), "the poll said a change");
    assert_eq!(set.engine.kept.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);
    assert!(!set.source.folder_unsaved());
}

#[test]
fn a_later_start_request_saves_a_folder_that_was_not_saved() {
    let mut set = new_pc();
    *set.engine.writes.lock().unwrap() = Err(SetupRefused::Settings);
    set.source.keep_folder();
    settle(&mut set, 1);
    start(&set);
    assert!(set.engine.kept.lock().unwrap().is_empty());
    *set.engine.writes.lock().unwrap() = Ok(());
    *set.engine.start_answer.lock().unwrap() = Ok(SyncStart::AlreadyRunning);
    start(&set);
    assert_eq!(set.engine.kept.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);
}

#[test]
fn the_folder_is_never_in_debug_output() {
    let secret = "/invented/secret-folder";
    for text in [
        format!("{:?}", Found::Ask(secret.into())),
        format!("{:?}", Found::ChoseEarlier(secret.into())),
        format!(
            "{:?}",
            FolderAsk::Ask {
                folder: secret.into(),
                said: Some(FolderSaid::Network),
                busy: true
            }
        ),
    ] {
        assert!(!text.contains("secret-folder"), "{text}");
    }
    let said = format!(
        "{:?}",
        FolderAsk::Ask {
            folder: secret.into(),
            said: Some(FolderSaid::Network),
            busy: true
        }
    );
    assert!(said.contains("Network") && said.contains("true"), "{said}");
}

// ---------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------

fn starts_of(fixture: &FixtureEngine) -> usize {
    fixture
        .calls()
        .iter()
        .filter(|call| **call == crate::shell::actions::FixtureCall::StartSync)
        .count()
}

/// The File Explorer step asks for the folder first: the suggestion is shown, nothing reads as "adding", a folder
/// the engine refuses is said with its reason, and the choice that is taken leads to the step's own states.
#[test]
fn the_window_asks_for_the_folder_and_says_why_one_was_not_taken() {
    let set = new_pc();
    *set.engine.rule.lock().unwrap() = Err(SyncFolderRefused::Network);
    let (mut rt, engine, fixture, first_run, platform) = window(set);
    fixture.set_gate_for_scene(ShellGate::FirstRun);
    wait_for(&mut rt, "the first run", |rt| rt.state.setup.is_some());
    wait_for(&mut rt, "the folder was read", |rt| {
        says(
            rt,
            beebeeb_engine::os_words::for_this_os("isn't in File Explorer yet").as_str(),
        )
    });
    assert!(!says(&rt, "Adding"), "nothing is being added while no folder is chosen");
    to_file_explorer(&mut rt);
    assert!(says(&rt, "Choose where Beebeeb's folder goes"));
    assert!(says(&rt, SUGGESTED), "the suggested folder is shown");
    assert!(!says(&rt, "Not now"), "the folder is not skipped from its own question");

    // The picked folder is on the network: said, nothing chosen, the question still up.
    platform
        .picks
        .lock()
        .unwrap()
        .push_back(Ok(Some(PathBuf::from(PICKED))));
    press(&mut rt, "Choose another folder\u{2026}");
    wait_for(&mut rt, "the reason", |rt| says(rt, "That folder is on the network"));
    assert!(says(&rt, "Choose where Beebeeb's folder goes") && says(&rt, SUGGESTED));
    assert!(!says(&rt, PICKED), "the refused folder is not shown as the choice");
    assert_eq!(first_run.chosen_for(&engine.stamp()), None);

    // The suggestion, once the rule lets it through: the step goes on to File Explorer's own states.
    *engine.rule.lock().unwrap() = Ok(());
    press(&mut rt, "Use this folder");
    wait_for(&mut rt, "the choice was taken", |rt| {
        says(
            rt,
            beebeeb_engine::os_words::for_this_os("Adding Beebeeb to File Explorer").as_str(),
        )
    });
    assert_eq!(first_run.chosen_for(&engine.stamp()), Some(PathBuf::from(SUGGESTED)));
    engine.set(Start::Running, EngineExplorer::Added);
    wait_for(&mut rt, "added", |rt| {
        says(
            rt,
            beebeeb_engine::os_words::for_this_os("is in File Explorer").as_str(),
        )
    });
}

/// "Skip setup" before a folder was chosen: the last page says File Explorer is off.
#[test]
fn skipping_before_a_folder_was_chosen_claims_no_file_explorer() {
    let set = new_pc();
    let (mut rt, _engine, fixture, ..) = window(set);
    fixture.set_gate_for_scene(ShellGate::FirstRun);
    wait_for(&mut rt, "the first run", |rt| rt.state.setup.is_some());
    wait_for(&mut rt, "the folder was read", |rt| {
        says(
            rt,
            beebeeb_engine::os_words::for_this_os("isn't in File Explorer yet").as_str(),
        )
    });
    rt.update(|s, _| {
        if let Some(ui) = s.setup.as_mut() {
            ui.skip();
        }
    });
    wait_for(&mut rt, "the last page", |rt| says(rt, "You're set up"));
    assert!(says(
        &rt,
        beebeeb_engine::os_words::for_this_os("File Explorer, Off").as_str()
    ));
}

/// Contract S2 (ruling Q3): a start that is refused in the first run opens the same refusal modal, once, over the
/// step; the step says sync did not start and offers another folder while none was kept; "Try again" asks for
/// one start.
#[test]
fn a_refused_start_shows_the_modal_in_the_first_run_and_another_folder_can_be_chosen() {
    let set = new_pc();
    let (mut rt, engine, fixture, first_run, platform) = window(set);
    fixture.set_gate_for_scene(ShellGate::FirstRun);
    wait_for(&mut rt, "the first run", |rt| rt.state.setup.is_some());
    wait_for(&mut rt, "the folder was read", |rt| {
        says(
            rt,
            beebeeb_engine::os_words::for_this_os("isn't in File Explorer yet").as_str(),
        )
    });
    to_file_explorer(&mut rt);
    press(&mut rt, "Use this folder");
    wait_for(&mut rt, "the choice was taken", |rt| {
        says(
            rt,
            beebeeb_engine::os_words::for_this_os("Adding Beebeeb to File Explorer").as_str(),
        )
    });

    // The start is refused: the folder is another app's sync folder.
    engine.set(
        Start::Refused(SyncStartRefused::FolderOfAnotherProvider),
        EngineExplorer::Unknown,
    );
    fixture.set_sync_refusal(Some(SyncOff {
        attempt: 1,
        kind: Refused::FolderOfAnotherProvider,
        folder: Some("Beebeeb".into()),
        in_place: None,
        unreadable: Default::default(),
    }));
    wait_for(&mut rt, "the modal", |rt| rt.state.shell.sync_off().is_some());
    assert_eq!(rt.state.shell.sync_off_opened(), 1);
    assert_eq!(rt.state.shell.app.gate(), ShellGate::FirstRun, "in the first run");
    assert!(
        rt.find("sync-off").is_some() && rt.state.shell.app.dialog().is_some(),
        "the modal's card is drawn over the first-run window"
    );
    assert!(
        says(
            &rt,
            beebeeb_engine::os_words::for_this_os("Beebeeb in File Explorer").as_str()
        ),
        "the first run is behind it"
    );
    for _ in 0..5 {
        rt.frame(0.1);
    }
    assert_eq!(rt.state.shell.sync_off_opened(), 1, "once per refused attempt");

    // "Try again" in the modal (the step behind it has one too: the modal's is the one in front): it closes,
    // and one start is asked for.
    let before = starts_of(&fixture);
    let rect = rt
        .elements()
        .into_iter()
        .rfind(|e| !e.exiting && e.role == "button" && e.label.as_deref() == Some("Try again"))
        .expect("the modal's Try again")
        .rect;
    let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    rt.frame(0.1);
    assert_eq!(starts_of(&fixture), before + 1);
    assert!(rt.state.shell.app.dialog().is_none());

    // The step behind it says sync did not start, and offers another folder: none was kept.
    wait_for(&mut rt, "sync did not start", |rt| {
        says(
            rt,
            beebeeb_engine::os_words::for_this_os("Sync didn't start on this PC").as_str(),
        )
    });
    platform
        .picks
        .lock()
        .unwrap()
        .push_back(Ok(Some(PathBuf::from(PICKED))));
    press(&mut rt, "Choose another folder\u{2026}");
    wait_for(&mut rt, "the new choice", |_| {
        first_run.chosen_for(&engine.stamp()) == Some(PathBuf::from(PICKED))
    });
    assert!(
        engine.kept.lock().unwrap().is_empty(),
        "a refused folder was never written"
    );
}

/// A start worked but the settings did not take the folder, while sync runs: the step says so and never "Added";
/// while sync does not run those words are not shown; "Try again" writes it.
#[test]
fn the_window_says_a_folder_that_was_not_saved_and_never_added() {
    let set = new_pc();
    let (mut rt, engine, fixture, first_run, _platform) = window(set);
    fixture.set_gate_for_scene(ShellGate::FirstRun);
    wait_for(&mut rt, "the first run", |rt| rt.state.setup.is_some());
    wait_for(&mut rt, "the folder was read", |rt| {
        says(
            rt,
            beebeeb_engine::os_words::for_this_os("isn't in File Explorer yet").as_str(),
        )
    });
    to_file_explorer(&mut rt);
    press(&mut rt, "Use this folder");
    wait_for(&mut rt, "the choice was taken", |rt| {
        says(
            rt,
            beebeeb_engine::os_words::for_this_os("Adding Beebeeb to File Explorer").as_str(),
        )
    });
    *engine.writes.lock().unwrap() = Err(SetupRefused::Settings);
    start_now(&*engine, &Mutex::new(None), &first_run);
    engine.set(Start::Running, EngineExplorer::Added);
    wait_for(&mut rt, "the unsaved folder", |rt| {
        says(rt, "Couldn't save your folder choice")
    });
    assert!(!says(
        &rt,
        beebeeb_engine::os_words::for_this_os("is in File Explorer").as_str()
    ));
    assert!(says(&rt, "Continue for now"));
    // Sync does not run: the step shows what the engine says.
    engine.set(
        Start::Refused(SyncStartRefused::FolderUnreadable),
        EngineExplorer::Unknown,
    );
    wait_for(&mut rt, "the refusal", |rt| says(rt, "Sync didn't start"));
    assert!(!says(&rt, "Couldn't save your folder choice"));
    engine.set(Start::Running, EngineExplorer::Added);
    wait_for(&mut rt, "unsaved again", |rt| {
        says(rt, "Couldn't save your folder choice")
    });
    *engine.writes.lock().unwrap() = Ok(());
    press(&mut rt, "Try again");
    wait_for(&mut rt, "saved", |rt| {
        says(
            rt,
            beebeeb_engine::os_words::for_this_os("is in File Explorer").as_str(),
        )
    });
    assert!(!says(&rt, "Couldn't save your folder choice"));
    assert_eq!(engine.kept.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);
}

/// A pick after a start worked is not taken: nothing changes, and the step says moving the folder is not here yet.
#[test]
fn a_pick_after_a_working_start_changes_nothing_and_says_so() {
    let set = new_pc();
    let (mut rt, engine, fixture, first_run, platform) = window(set);
    fixture.set_gate_for_scene(ShellGate::FirstRun);
    wait_for(&mut rt, "the first run", |rt| rt.state.setup.is_some());
    wait_for(&mut rt, "the folder was read", |rt| {
        says(
            rt,
            beebeeb_engine::os_words::for_this_os("isn't in File Explorer yet").as_str(),
        )
    });
    to_file_explorer(&mut rt);
    // A start worked (the question was still up on the screen).
    first_run.choose(engine.stamp(), PathBuf::from(SUGGESTED));
    start_now(&*engine, &Mutex::new(None), &first_run);
    engine.set(Start::Running, EngineExplorer::Added);
    platform
        .picks
        .lock()
        .unwrap()
        .push_back(Ok(Some(PathBuf::from(PICKED))));
    press(&mut rt, "Choose another folder\u{2026}");
    wait_for(&mut rt, "the words", |rt| {
        says(rt, "Beebeeb already syncs in another folder")
    });
    assert!(says(
        &rt,
        "Moving your Beebeeb folder isn't available in this version yet"
    ));
    assert!(
        platform.pick_asks.lock().unwrap().is_empty(),
        "the picker was not opened"
    );
    assert_eq!(engine.started.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);
    assert_eq!(engine.kept.lock().unwrap().clone(), [PathBuf::from(SUGGESTED)]);
    press(&mut rt, "OK");
    wait_for(&mut rt, "back to the step", |rt| {
        !says(rt, "Beebeeb already syncs in another folder")
    });
}
