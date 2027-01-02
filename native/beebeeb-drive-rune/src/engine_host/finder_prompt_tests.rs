//! The Files window's prompt for a Finder that is turned off: when the rule says so, and the two lines the app
//! writes (stderr and the log file) when the prompt appears and when it goes. The call sites are pinned from the
//! sources, as the reconciler's own wiring is (`finder_setup_tests.rs`).

use super::*;
use beebeeb_engine::finder_setup::launch_location::LaunchLocation;

fn view(setup: FinderSetup, reason: Option<FinderFailureReason>) -> FinderSetupView {
    let mut view = FinderSetupView::initial(LaunchLocation::Applications);
    view.setup = setup;
    view.reason = reason;
    view
}

/// Runs `body` with the file log as this thread's subscriber and returns the file's text, as `log_file`'s own tests do.
fn logged(body: impl FnOnce()) -> String {
    let dir = tempfile::tempdir().unwrap();
    let log = crate::log_file::AppLog::open(dir.path(), crate::log_file::MAX_FILE_BYTES).expect("the log opens");
    tracing::subscriber::with_default(log, body);
    std::fs::read_to_string(dir.path().join(crate::log_file::FILE_NAME)).unwrap_or_default()
}

/// The off state prompts, for a window that shows Files; the on, unknown (being set up) and signed-out or locked
/// states do not; and a failure of Finder setup for any other reason is not this prompt.
#[test]
fn only_a_finder_turned_off_in_system_settings_prompts_and_only_over_an_open_window() {
    use FinderFailureReason as R;
    use FinderSetup as S;
    let cases = [
        (S::UserDisabled, Some(R::UserDisabled), true),
        (S::UserDisabled, None, true),
        // Settings › Beebeeb in Finder gives a failure with this reason the same sentence and the same button.
        (S::Failed, Some(R::UserDisabled), true),
        (S::Ready, None, false),
        // Being set up, and not set up yet: not known, so nothing is said.
        (S::Adding, None, false),
        (S::Missing, None, false),
        (S::Missing, Some(R::NotInApplications), false),
        (S::Failed, Some(R::Timeout), false),
        (S::Failed, Some(R::ExtensionLoading), false),
        (S::Failed, Some(R::FolderTaken), false),
        (S::Failed, Some(R::Signing), false),
        (S::Failed, Some(R::NotInApplications), false),
        (S::Failed, Some(R::Unknown), false),
        (S::Failed, None, false),
    ];
    for (setup, reason, prompts) in cases {
        let v = view(setup, reason);
        assert_eq!(
            turned_off(true, &v),
            prompts,
            "{setup:?} {reason:?}, signed in and unlocked"
        );
        assert!(
            !turned_off(false, &v),
            "{setup:?} {reason:?}: never while signed out or locked"
        );
    }
    // What the app reads before the reconciler has said anything (and on Windows and Linux, always).
    assert!(!turned_off(
        true,
        &FinderSetupView::initial(LaunchLocation::Applications)
    ));
}

/// With no reconciler running (a test build, another system) the window's source reads "not turned off", and says
/// nothing.
#[test]
fn without_a_reconciler_the_watch_reads_no_prompt_and_writes_nothing() {
    let watch = Watch::default();
    let text = logged(|| {
        assert!(!watch.read(true));
        assert!(!watch.read(false));
    });
    assert_eq!(text, "", "{text}");
}

/// One line when the prompt appears, one when it goes (with why), none for a look that found the same.
#[test]
fn a_change_of_the_prompt_writes_one_line_and_a_repeat_none() {
    let watch = Watch::default();
    let text = logged(|| {
        watch.note(false, true, FinderSetup::Ready);
        watch.note(true, true, FinderSetup::UserDisabled);
        watch.note(true, true, FinderSetup::UserDisabled);
        // The person turned the switch on: the reconciler is setting Finder up, then it is ready.
        watch.note(false, true, FinderSetup::Adding);
        watch.note(false, true, FinderSetup::Ready);
        // Off again while the app runs, then the window locks (the state stays, the prompt goes), then it unlocks.
        watch.note(true, true, FinderSetup::UserDisabled);
        watch.note(false, false, FinderSetup::UserDisabled);
        watch.note(true, true, FinderSetup::UserDisabled);
        // And a state that is neither on nor setting up.
        watch.note(false, true, FinderSetup::Failed);
    });
    let lines: Vec<&str> = text.lines().collect();
    let said = |at: usize, words: &str| {
        assert!(lines[at].contains(words), "line {at} should say {words:?}: {text}");
    };
    assert_eq!(lines.len(), 6, "{text}");
    said(0, " INFO ");
    said(
        0,
        "files: the Finder prompt is shown, Finder is turned off in System Settings",
    );
    said(1, "files: the Finder prompt is gone, Finder is being set up");
    said(
        2,
        "files: the Finder prompt is shown, Finder is turned off in System Settings",
    );
    said(3, "files: the Finder prompt is gone, signed out or locked");
    said(
        4,
        "files: the Finder prompt is shown, Finder is turned off in System Settings",
    );
    said(5, "files: the Finder prompt is gone, Finder is not turned off");
}

/// The log file keeps a word only when the vocabulary knows it: the lines must reach the file whole, not as `<…>`.
#[test]
fn the_lines_reach_the_log_file_with_every_word() {
    let watch = Watch::default();
    let text = logged(|| {
        watch.note(true, true, FinderSetup::UserDisabled);
        watch.note(false, true, FinderSetup::Ready);
        watch.note(true, true, FinderSetup::UserDisabled);
        watch.note(false, true, FinderSetup::Adding);
        watch.note(true, true, FinderSetup::UserDisabled);
        watch.note(false, false, FinderSetup::UserDisabled);
        watch.note(true, true, FinderSetup::UserDisabled);
        watch.note(false, true, FinderSetup::Missing);
    });
    assert_eq!(text.lines().count(), 8, "{text}");
    assert!(
        !text.contains("<\u{2026}>"),
        "a word of the lines is not in the vocabulary: {text}"
    );
    for words in [
        "files: the Finder prompt is shown, Finder is turned off in System Settings",
        "files: the Finder prompt is gone, Finder is ready",
        "files: the Finder prompt is gone, Finder is being set up",
        "files: the Finder prompt is gone, signed out or locked",
        "files: the Finder prompt is gone, Finder is not turned off",
    ] {
        assert!(text.contains(words), "missing {words:?}: {text}");
    }
}

/// The same words reach stderr (the real-app test lane keeps the app's stderr), state words only.
#[test]
fn the_same_words_go_to_stderr_and_name_no_path_or_file() {
    let own = include_str!("finder_prompt.rs");
    for words in [
        "beebeeb files: the Finder prompt is shown (Finder is turned off in System Settings)",
        "beebeeb files: the Finder prompt is gone (Finder is ready)",
        "beebeeb files: the Finder prompt is gone (Finder is being set up)",
        "beebeeb files: the Finder prompt is gone (signed out or locked)",
        "beebeeb files: the Finder prompt is gone (Finder is not turned off)",
    ] {
        assert!(own.contains(words), "missing: {words}");
    }
}

/// Where the rule is read, and who gives the reconciler its window.
#[test]
fn the_global_source_and_the_shell_are_wired_to_the_prompt() {
    let sync = include_str!("sync.rs");
    assert!(
        sync.contains("status.finder_off = self.finder.read(view.gate == EngineGate::Ready);"),
        "the global source reads the prompt, for a window that shows Files only"
    );
    let shell = include_str!("../shell/mod.rs");
    assert!(
        shell.contains("crate::engine_host::finder_setup::watch_window(move || {"),
        "the shell tells the reconciler its window"
    );
    assert!(
        shell.contains(".is_some_and(rune::AppHandle::is_visible)"),
        "the answer is the window's own (shown, not hidden or closed)"
    );
    let setup = include_str!("finder_setup.rs");
    assert!(
        setup.contains("fn window_visible(&self) -> bool {\n            self.session.window_visible()\n        }"),
        "the port asks the session, which asks the window: the slow poll reads while a window shows"
    );
}
