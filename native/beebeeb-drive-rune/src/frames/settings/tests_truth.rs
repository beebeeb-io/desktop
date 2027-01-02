//! Settings that must say what is true: a toast reaches the person on every pane (GEN-11).

use crate::{State, init, view};
use rune::{Env, Runtime};

fn runtime(frame: &str) -> Runtime<State> {
    let mut state = init();
    assert!(super::scene(frame, &mut state), "{frame} is a built frame");
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (958.0, 998.0), env);
    rt.frame(0.0);
    rt
}

fn drawn(rt: &Runtime<State>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .map(|e| e.text.unwrap_or_default())
}

/// General, About and Diagnostics drew no toast: "Could not open that page", "Copied" and a missing licence
/// notice were invisible. The toast of the state is on each of the three panes' draw.
#[test]
fn a_toast_is_drawn_on_general_about_and_diagnostics() {
    for (frame, pane) in [("DW-0701", "General"), ("DW-0751", "About"), ("DW-0790", "Diagnostics")] {
        let mut rt = runtime(frame);
        assert_eq!(drawn(&rt, "toast-0-text"), None, "{pane}: no toast before");
        rt.state.settings.toast = Some("Could not open that page");
        rt.frame(0.016);
        rt.settle_all();
        rt.frame(0.016);
        assert_eq!(
            drawn(&rt, "toast-0-text").as_deref(),
            Some("Could not open that page"),
            "{pane}: the toast is drawn"
        );
    }
}

#[cfg(target_os = "macos")]
fn all_words(rt: &Runtime<State>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .flat_map(|e| [e.text, e.label])
        .flatten()
        .collect()
}

fn settled(mut rt: Runtime<State>) -> Runtime<State> {
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
    rt
}

#[cfg(target_os = "macos")]
use super::drive::SyncStatus;
use super::drive::{BoardDrive, Control, DriveSettings};

fn drawn_key(rt: &Runtime<State>, key: &str) -> bool {
    rt.elements()
        .into_iter()
        .any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

/// SYN-07: a Mac stores a limit nothing evicts to, so the "Limit for downloaded files" row is not drawn where the source says so.
#[test]
fn the_limit_row_is_not_drawn_where_the_source_hides_it() {
    let drawn = |hide: bool| {
        let mut rt = runtime("DW-0746");
        let mut drive = BoardDrive::new();
        if hide {
            drive = drive.without(Control::DownloadLimit);
        }
        rt.state.settings.drive = Box::new(drive);
        let rt = settled(rt);
        drawn_key(&rt, "row-sync-limit")
    };
    assert!(drawn(false), "a source that honours it draws the row");
    assert!(!drawn(true), "a source that does not, does not");
}

/// BWD-04: no switch for a choice nothing applies.
#[test]
fn the_metered_switch_is_not_drawn_where_the_source_hides_it() {
    let drawn = |hide: bool| {
        let mut rt = runtime("DW-0785");
        let mut drive = BoardDrive::new();
        if hide {
            drive = drive.without(Control::SyncOnMetered);
        }
        rt.state.settings.drive = Box::new(drive);
        let rt = settled(rt);
        drawn_key(&rt, "bw-metered")
    };
    // Windows is where the switch lives (a Mac has no metered network to wait on): the source decides there.
    if crate::ui::skin::current() == crate::ui::skin::Skin::Windows {
        assert!(drawn(false), "a source that applies it draws the switch");
    } else {
        assert!(!drawn(false), "a Mac draws no such switch");
        assert!(
            BoardDrive::new().shows(Control::SyncOnMetered),
            "the board's source applies it"
        );
    }
    assert!(!drawn(true), "a source that does not, does not");
    assert!(
        !BoardDrive::new()
            .without(Control::SyncOnMetered)
            .shows(Control::SyncOnMetered)
    );
}

/// SYN-03 (a Mac): Repair only restarts sync, so the question says that and not what Windows does to its location.
#[cfg(target_os = "macos")]
#[test]
fn repair_on_a_mac_promises_only_the_restart() {
    // A-sync-restart: the Mac's Repair (DW-0746c) is the Finder question, which says what the design says.
    let rt = settled(runtime("A-sync-restart"));
    let words = all_words(&rt).join(" | ");
    assert!(
        !words.contains("removes its"),
        "no promise about the Finder location: {words}"
    );
    assert!(words.contains("stops syncing and starts again"), "{words}");
    assert!(
        words.contains("Files waiting to upload are kept"),
        "the part that is true stays: {words}"
    );
}

/// FND-11 (a Mac): the Finder page's Sync row says what the engine says, not a fixed "Up to date".
#[cfg(target_os = "macos")]
#[test]
fn the_finder_page_says_the_engines_sync_words() {
    let mut rt = runtime("DM-18-ready");
    rt.state.settings.drive = Box::new(BoardDrive::new().with_sync_status(SyncStatus::Running("Sync is off".into())));
    let rt = settled(rt);
    let title = drawn(&rt, "summary-sync-title").unwrap_or_default();
    assert_eq!(title, "Sync is off");
}

/// GEN-11: a failure line of the shell (a page that did not open) was stderr only; a launch from the Dock has no
/// stderr. It is a line of the log file too, in the file's own words.
#[test]
fn a_settings_failure_line_reaches_the_log_file() {
    use crate::log_file::{AppLog, FILE_NAME, MAX_FILE_BYTES};
    let dir = tempfile::tempdir().unwrap();
    let log = AppLog::open(dir.path(), MAX_FILE_BYTES).expect("the log opens");
    tracing::subscriber::with_default(log, || {
        crate::shell::host::log("a web page did not open");
    });
    let text = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap_or_default();
    assert!(
        text.contains("a web page did not open"),
        "the line is in the file: {text:?}"
    );
}

/// The settings search list finds a security row by the words people use for it: both the old and the new name
/// of approving a sign-in on another device.
#[test]
fn the_settings_search_finds_both_ways_to_name_approving_a_sign_in() {
    use crate::shell::app::SettingsPage;
    for word in ["approve a sign-in", "sign in a new device"] {
        assert!(
            crate::ui::settings_shell::SearchResults::of(word).contains(&SettingsPage::Security),
            "{word} finds Security"
        );
    }
}

/// The settings search finds a page by the everyday words for its rows: the master key by each of its names, an
/// update, and a folder that moved.
#[test]
fn the_settings_search_finds_the_master_key() {
    use crate::shell::app::SettingsPage;
    for (word, page) in [
        ("master key", SettingsPage::Security),
        ("recovery", SettingsPage::Security),
        ("12 words", SettingsPage::Security),
        ("update", SettingsPage::General),
        ("moved folder", SettingsPage::Backups),
    ] {
        assert!(
            crate::ui::settings_shell::SearchResults::of(word).contains(&page),
            "{word} finds {}",
            page.label()
        );
    }
}
