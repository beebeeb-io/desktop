//! The update's button as drawn (DW-0781's banner, DW-0789b's dialog) at each step of the one press: its words, what
//! a press asks for, and that it waits while the press is worked on. The board draws the version on offer only; the
//! other steps are the board sample with `BoardSettings::with_update_press`.

use super::source::{BoardSettings, Press, UPDATE_CAPTION};
use super::{Dialog, Intent};
use crate::{init, view, State};
use rune::{Env, Runtime};

/// `frame` drawn on `source`, with the app's own keys and poll.
fn on(frame: &str, source: BoardSettings) -> Runtime<State> {
    let mut state = init();
    assert!(super::scene(frame, &mut state), "{frame} is a built frame");
    state.settings.source = Box::new(source);
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (958.0, 638.0), env);
    rt.on_key = Some(crate::shell::host::on_key);
    rt.poll = Some(crate::shell::host::poll);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.016);
    rt
}

fn text(rt: &Runtime<State>, key: &str) -> String {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .and_then(|e| e.text)
        .unwrap_or_else(|| panic!("no text keyed {key}"))
}

fn click(rt: &mut Runtime<State>, key: &str) {
    let r = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("no element keyed {key}"))
        .rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.settle_all();
    rt.frame(0.016);
}

/// General with a newer version on offer: ONE press, the board's "Restart to update", the caption, and a click asks
/// for it (nothing else). After a step of it failed: "Try again", the failure's words in the caption's place, and a
/// click asks for the same press.
#[test]
fn general_offers_the_one_press_and_a_click_asks_for_it() {
    let mut rt = on("DW-0781", BoardSettings::new().with_update_press(Press::Restart, None));
    assert_eq!(text(&rt, "summary-update-title"), "Version 0.9.2 is available");
    assert_eq!(text(&rt, "btn-0-label"), "Restart to update");
    assert_eq!(text(&rt, "summary-update-line"), UPDATE_CAPTION);
    click(&mut rt, "btn-0");
    assert_eq!(rt.state.settings.intents, vec![Intent::RestartToUpdate]);

    let failed = "The installer did not start. Nothing was installed.";
    let mut rt = on(
        "DW-0781",
        BoardSettings::new().with_update_press(Press::Retry, Some(failed)),
    );
    assert_eq!(text(&rt, "btn-0-label"), "Try again");
    assert_eq!(text(&rt, "summary-update-line"), failed);
    click(&mut rt, "btn-0");
    assert_eq!(rt.state.settings.intents, vec![Intent::RestartToUpdate]);
}

/// Where another press cannot help: the button opens the download page and asks for nothing else, from General and from
/// the notes.
#[test]
fn the_download_page_takes_the_place_of_try_again() {
    let says = "The update did not pass Beebeeb’s check. Download it from beebeeb.io/download.";
    for (frame, button) in [("DW-0781", "btn-0"), ("DW-0789b", "btn-2")] {
        let source = BoardSettings::new().with_update_press(Press::DownloadPage, Some(says));
        let mut rt = on(frame, source);
        assert_eq!(text(&rt, &format!("{button}-label")), "Open download page");
        click(&mut rt, button);
        assert_eq!(rt.state.settings.intents, vec![Intent::Web("download")], "{frame}");
    }
}

/// While a press is worked on the banner says what is happening in the caption's place, and the button takes no
/// press.
#[test]
fn a_press_being_worked_on_says_what_happens_and_takes_no_press() {
    let says = "Downloading version 0.9.2: 40 %";
    let mut rt = on(
        "DW-0781",
        BoardSettings::new().with_update_press(Press::Wait, Some(says)),
    );
    assert_eq!(text(&rt, "summary-update-line"), says);
    click(&mut rt, "btn-0");
    assert!(rt.state.settings.intents.is_empty(), "{:?}", rt.state.settings.intents);
}

/// The notes' button follows the step too, and a press closes the dialog: Restart to update, or Try again after a
/// step failed; while the press is worked on it takes no press and the dialog stays.
#[test]
fn the_notes_button_follows_the_step_and_closes_the_dialog() {
    // While the press has words (what failed, its step, why it waits) the caption says them, as General does.
    let failed = "The installer did not start. Nothing was installed.";
    let rt = on(
        "DW-0789b",
        BoardSettings::new().with_update_press(Press::Retry, Some(failed)),
    );
    assert_eq!(text(&rt, "dlg-text-0"), failed);
    assert_eq!(text(&rt, "btn-2-label"), "Try again");

    let mut rt = on("DW-0789b", BoardSettings::new().with_update_press(Press::Retry, None));
    assert_eq!(rt.state.settings.dialog, Some(Dialog::ReleaseNotes));
    assert_eq!(text(&rt, "dlg-text-0"), UPDATE_CAPTION);
    assert_eq!(text(&rt, "btn-2-label"), "Try again");
    click(&mut rt, "btn-2");
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(rt.state.settings.intents, vec![Intent::RestartToUpdate]);

    let mut rt = on("DW-0789b", BoardSettings::new());
    assert_eq!(text(&rt, "btn-2-label"), "Restart to update");
    click(&mut rt, "btn-2");
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(rt.state.settings.intents, vec![Intent::RestartToUpdate]);

    let mut rt = on("DW-0789b", BoardSettings::new().with_update_press(Press::Wait, None));
    click(&mut rt, "btn-2");
    assert_eq!(rt.state.settings.dialog, Some(Dialog::ReleaseNotes), "it stays");
    assert!(rt.state.settings.intents.is_empty());
}

/// Notes longer than the window: the body scrolls, and the title and both buttons stay inside the window.
#[test]
fn long_notes_keep_the_title_and_the_buttons_in_the_window() {
    let lines = vec!["- **Fixed:** a line long enough to wrap over two lines of the dialog, many times over.".to_string(); 40];
    let rt = on("DW-0789b", BoardSettings::new().with_note_lines(lines));
    for key in ["dlg-title", "btn-2", "btn-3"] {
        let [_, y, _, h] = element(&rt, key).unwrap_or_else(|| panic!("{key} is drawn")).rect;
        assert!(y >= 0.0 && y + h <= 638.0, "{key} at {y} + {h}");
    }
    assert!(text(&rt, "dlg-li-0").starts_with("Fixed: a line"));
}

/// General drawn on `source` (A-general), tall enough for the update rows.
fn general_on(source: BoardSettings) -> Runtime<State> {
    let mut state = init();
    state.settings.source = Box::new(source);
    super::open_on(&mut state, "DW-0701");
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (958.0, 1038.0), env);
    rt.on_key = Some(crate::shell::host::on_key);
    rt.poll = Some(crate::shell::host::poll);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.016);
    rt
}

fn element(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

/// Review of #441: where the release notes do not open (the app with no newer version on offer), General draws no row
/// that opens nothing: no "Release notes" row, and the older channel's row only tells. Where they open (a newer
/// version on offer), the row is drawn as the board draws it, with its button.
#[test]
fn general_draws_no_row_to_release_notes_that_do_not_open() {
    let rt = general_on(BoardSettings::new().with_update_press(Press::Restart, None).with_notes_closed());
    assert_eq!(text(&rt, "row-general-channel-title"), "Release channel");
    assert!(element(&rt, "row-general-notes").is_none(), "no Release notes row");
    let rt = general_on(BoardSettings::new());
    assert!(element(&rt, "row-general-notes").is_none(), "nothing newer, no notes");
    let mut rt = general_on(BoardSettings::new().with_update_press(Press::Restart, None));
    assert_eq!(text(&rt, "row-general-notes-title"), "Release notes");
    assert_eq!(text(&rt, "row-general-notes-desc"), "What changed in 0.9.2");
    click(&mut rt, "row-general-notes");
    assert_eq!(rt.state.settings.dialog, Some(Dialog::ReleaseNotes));

    let mut rt = general_on(BoardSettings::new().with_older_channel());
    assert_eq!(text(&rt, "row-general-older-title"), "Newest on Stable");
    assert_eq!(text(&rt, "row-general-older-value"), "0.9.0");
    assert_ne!(element(&rt, "row-general-older").expect("the older channel's row").role, "link");
    click(&mut rt, "row-general-older");
    assert_eq!(rt.state.settings.dialog, None);
    assert!(rt.state.settings.intents.is_empty(), "{:?}", rt.state.settings.intents);
}

/// A refused update while no newer version is known: the reason is said above the page, and the row does not say "up to
/// date". With a newer version on offer its card says it, once.
#[test]
fn a_refused_update_is_said_also_without_a_version_on_offer() {
    let words = "The update did not install and could not be put back.";
    let rt = general_on(BoardSettings::new().with_update_refused(words));
    assert_eq!(text(&rt, "general-update-refused-text"), words);
    assert_eq!(text(&rt, "row-general-check-desc"), "Version 0.9.1");

    let offered = BoardSettings::new().with_update_refused(words).with_update_press(Press::DownloadPage, Some(words));
    let rt = general_on(offered);
    assert!(element(&rt, "general-update-refused").is_none(), "the card says it");
    assert_eq!(text(&rt, "summary-update-line"), words);
    assert_eq!(text(&rt, "row-general-check-desc"), "Version 0.9.1 · update available");
}

/// A test or local build has no updater: General still draws the update rows, disabled, with the one plain line.
/// Check now takes no press and the Release channel row opens no menu.
#[test]
fn general_draws_the_update_rows_disabled_without_an_updater() {
    let mut rt = general_on(BoardSettings::new().with_no_updater().with_notes_closed());
    assert_eq!(text(&rt, "row-general-check-title"), "Check for updates");
    assert_eq!(text(&rt, "row-general-check-desc"), "Unavailable in this test build");
    assert_eq!(text(&rt, "row-general-channel-desc"), "Unavailable in this test build");
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some(super::about::NO_UPDATER_LINE)),
        "the one line says why"
    );
    click(&mut rt, "row-general-check");
    click(&mut rt, "row-general-channel");
    assert!(rt.state.settings.intents.is_empty());
    assert!(rt.state.settings.menu.is_none());
}

/// Check now asks the source to check; a failed check says so in the row's line.
#[test]
fn general_check_now_asks_and_a_failed_check_says_so() {
    let rt = general_on(BoardSettings::new().with_check_failed());
    assert_eq!(text(&rt, "row-general-check-desc"), "Couldn't check for updates. Try again in a moment");
    let rt = general_on(BoardSettings::new());
    assert_eq!(text(&rt, "row-general-check-desc"), "Version 0.9.1 · up to date");
}
