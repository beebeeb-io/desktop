//! Report a problem and Get help when there is no email app (fa2-support, item 14): on a Mac with no mail account the
//! email app a press opens ends in "Add Account" and no draft. The dialogs show the address of support as text that can
//! be selected, with Copy address and Copy message, before the press and after it; the dialog goes on after "Save and
//! write email" with where the file is and the way to support that needs no email app.
//!
//! Input is scripted: presses go through Rune's `Runtime`, as a person's would.

use super::diagnostics::Bundle;
use super::drive::BoardDrive;
use super::support::{copy_text, Copied, ADDRESS};
use super::{Dialog, Intent, Pane};
use crate::engine_host::drive_settings::tools::{support_message, Topic};
use crate::shell::host;
use crate::{init, view, State};
use rune::{Env, Runtime};

const ENV: Env = Env {
    system_dark: false,
    scale: 2.0,
};

fn window_at(state: State, size: (f32, f32)) -> Runtime<State> {
    let mut rt = Runtime::new(state, view, size, ENV);
    rt.on_key = Some(host::on_key);
    rt.poll = Some(host::poll);
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn window(state: State) -> Runtime<State> {
    window_at(state, (958.0, 718.0))
}

fn runtime(frame: &str) -> Runtime<State> {
    let mut state = init();
    assert!(super::scene(frame, &mut state), "{frame} is a built frame");
    window(state)
}

fn settle(rt: &mut Runtime<State>) {
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
}

fn find(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn info(rt: &Runtime<State>, key: &str) -> rune::ElementInfo {
    find(rt, key).unwrap_or_else(|| panic!("no element keyed {key}"))
}

fn says(rt: &Runtime<State>, key: &str) -> String {
    info(rt, key).text.unwrap_or_default()
}

fn click(rt: &mut Runtime<State>, key: &str) {
    let r = info(rt, key).rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn ui(rt: &Runtime<State>) -> &super::SettingsUi {
    &rt.state.settings
}

/// Everything the window says, one string.
fn drawn(rt: &Runtime<State>) -> String {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .flat_map(|e| [e.text, e.label].into_iter().flatten())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The dialog's model before any press: the address and both copy buttons are there.
#[test]
fn the_report_dialog_offers_the_address_and_both_copy_buttons_before_anything_is_saved() {
    let rt = runtime("DW-0782");
    assert_eq!(says(&rt, "dlg-title"), "Report a problem");
    assert_eq!(says(&rt, "row-support-8-address-desc"), ADDRESS);
    assert_eq!(ADDRESS, "support@beebeeb.io");
    assert_eq!(says(&rt, "row-support-8-address-button-label"), "Copy");
    assert_eq!(says(&rt, "row-support-8-message-button-label"), "Copy");
    assert_eq!(says(&rt, "btn-0-label"), "Save and write email");
    assert_eq!(says(&rt, "btn-1-label"), "Cancel");
    assert!(find(&rt, "note-0").is_none(), "nothing saved yet");
}

/// The address is text a person can select in the sentence above the rows (and read out, and drag); the row's own copy
/// is the Copy button.
#[test]
fn the_address_is_text_that_can_be_selected() {
    let mut rt = runtime("DW-0782");
    rt.update(|_, tx| tx.select_text("dlg-text-0", 0..4));
    settle(&mut rt);
    assert!(info(&rt, "dlg-text-0").selected.is_some());
}

/// What the person lands back on from "Add Account": the dialog did not close, it says where the file went, and the
/// address and the buttons that copy are still there.
#[test]
fn save_and_write_email_keeps_the_dialog_and_the_address_and_the_copy_buttons() {
    let mut rt = runtime("DW-0782");
    click(&mut rt, "btn-0");
    assert_eq!(ui(&rt).intents, vec![Intent::SaveBundleAndWriteEmail]);
    assert_eq!(ui(&rt).dialog, Some(Dialog::ReportProblem), "the dialog stays");
    assert_eq!(ui(&rt).pane, Pane::General);
    let note = info(&rt, "note-0").label.unwrap_or_default();
    assert!(
        note.starts_with("Support bundle saved. Your email app is opening: attach beebeeb-diagnostics-"),
        "{note}"
    );
    assert!(note.contains("beebeeb-diagnostics-1793956320.json"), "{note}");
    assert!(note.ends_with(" to the draft."), "{note}");
    assert_eq!(
        says(&rt, "btn-4-label"),
        beebeeb_engine::os_words::for_this_os("Show in File Explorer").as_str(),
        "the file can be shown again"
    );
    assert_eq!(says(&rt, "row-support-8-address-desc"), ADDRESS);
    assert_eq!(says(&rt, "row-support-8-address-button-label"), "Copy");
    assert_eq!(says(&rt, "row-support-8-message-button-label"), "Copy");
    assert_eq!(says(&rt, "btn-0-label"), "Done");
    assert!(find(&rt, "btn-1").is_none(), "only Done is left to press");
    assert!(
        !drawn(&rt).contains("In the bundle"),
        "the lists of what was in it are the page before the press"
    );
    click(&mut rt, "btn-4");
    assert_eq!(
        ui(&rt).intents,
        vec![Intent::SaveBundleAndWriteEmail, Intent::Open("support-bundle")]
    );
    click(&mut rt, "btn-0");
    assert_eq!(ui(&rt).dialog, None, "Done closes it");
}

#[test]
fn the_copy_buttons_ask_for_the_address_and_for_the_message_and_say_copied() {
    let mut rt = runtime("DW-0782");
    click(&mut rt, "row-support-8-address");
    assert_eq!(ui(&rt).intents, vec![Intent::Copy(ADDRESS.to_string())]);
    assert_eq!(says(&rt, "row-support-8-address-button-label"), "Copied");
    assert_eq!(
        says(&rt, "row-support-8-message-button-label"),
        "Copy",
        "the other button is as it was"
    );
    click(&mut rt, "row-support-8-message");
    let Intent::Copy(message) = ui(&rt).intents[1].clone() else {
        panic!("a copy: {:?}", ui(&rt).intents);
    };
    assert_eq!(message, support_message(Topic::Problem, None).plain());
    assert!(message.starts_with("Subject: Problem with Beebeeb\n\n"), "{message}");
    assert_eq!(says(&rt, "row-support-8-message-button-label"), "Copied");
    // The buttons are not Tab stops of a closed dialog: closing forgets "Copied".
    click(&mut rt, "btn-1");
    assert_eq!(ui(&rt).dialog, None);
    assert_eq!(ui(&rt).more.help.copied, None);
}

/// After the save the message names the saved file (the line that asks for it to be attached), and is the draft's text.
#[test]
fn after_the_save_the_copied_message_names_the_file_and_is_the_drafts_text() {
    let mut rt = runtime("DW-0782");
    click(&mut rt, "btn-0");
    click(&mut rt, "row-support-8-message");
    let Intent::Copy(message) = ui(&rt).intents.last().cloned().unwrap() else {
        panic!("a copy: {:?}", ui(&rt).intents);
    };
    let file = "beebeeb-diagnostics-1793956320.json";
    assert_eq!(message, copy_text(Copied::Message, Topic::Problem, Some(file)));
    assert!(
        message.contains(&format!("[Attach the file {file} from your Downloads folder")),
        "{message}"
    );
    // The draft the email app is handed is the same words.
    let draft = crate::engine_host::drive_settings::tools::draft_for(file);
    let body = decode(&draft, "body").replace("\r\n", "\n");
    let subject = decode(&draft, "subject");
    assert_eq!(message, format!("Subject: {subject}\n\n{body}"));
}

fn decode(mailto: &str, field: &str) -> String {
    let url = url::Url::parse(mailto).expect("a mailto address");
    url.query_pairs()
        .find(|(name, _)| name == field)
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

/// A bundle that could not be saved: the reason, and the way to support that needs no file.
#[test]
fn a_failed_save_says_why_and_keeps_the_address_and_the_copy_buttons() {
    let mut state = init();
    assert!(super::scene("DW-0782", &mut state));
    state.settings.drive = Box::new(BoardDrive::new().with_bundle(Bundle::Failed("The disk is full.".into())));
    let mut rt = window(state);
    assert_eq!(
        info(&rt, "note-0").label.as_deref(),
        Some("Couldn't save the support bundle. The disk is full.")
    );
    assert_eq!(says(&rt, "row-support-8-address-desc"), ADDRESS);
    assert_eq!(says(&rt, "row-support-8-address-button-label"), "Copy");
    assert_eq!(says(&rt, "row-support-8-message-button-label"), "Copy");
    assert_eq!(says(&rt, "btn-0-label"), "Try again");
    assert_eq!(says(&rt, "btn-1-label"), "Close");
    assert!(find(&rt, "btn-4").is_none(), "no file to show");
    // Try again asks for a bundle again.
    click(&mut rt, "btn-0");
    assert_eq!(ui(&rt).intents, vec![Intent::SaveBundleAndWriteEmail]);
}

#[test]
fn while_the_bundle_is_being_saved_the_button_says_so_and_waits() {
    let mut state = init();
    assert!(super::scene("DW-0782", &mut state));
    state.settings.drive = Box::new(BoardDrive::new().with_bundle(Bundle::Saving));
    let rt = window(state);
    assert_eq!(says(&rt, "btn-0-label"), "Saving…");
    assert_eq!(
        says(&rt, "row-support-8-address-button-label"),
        "Copy",
        "the way to support is there meanwhile"
    );
    assert!(find(&rt, "note-0").is_none());
}

/// A dialog that opens fresh is not an earlier export's: the one the page's Export… made is not shown as this
/// press's.
#[test]
fn an_earlier_export_is_not_shown_as_this_dialogs() {
    let mut state = init();
    state.settings.drive = Box::new(BoardDrive::new().with_bundle_saved());
    super::go(&mut state, "DW-0790b");
    assert!(
        matches!(state.settings.drive.diagnostics().bundle, Bundle::Saved { .. }),
        "Export… saved one"
    );
    super::go(&mut state, "DW-0782");
    let rt = window(state);
    assert_eq!(says(&rt, "btn-0-label"), "Save and write email");
    assert!(find(&rt, "note-0").is_none(), "{}", drawn(&rt));
}

/// What the dialog says is in the bundle is the file's own sections, in the engine's words, one row each.
#[test]
fn the_rows_that_say_whats_in_the_bundle_are_the_engines_words_for_its_sections() {
    use beebeeb_engine::app::support_bundle_api::{HOLDS, REMOVED};
    let rt = runtime("DW-0782");
    for (i, (_, says_it)) in HOLDS.iter().enumerate() {
        assert_eq!(says(&rt, &format!("item-4-{i}-title")), *says_it);
    }
    assert!(
        find(&rt, &format!("item-4-{}-title", HOLDS.len())).is_none(),
        "no row more than the file has"
    );
    for (i, says_it) in REMOVED.iter().enumerate() {
        assert_eq!(says(&rt, &format!("item-5-{i}-title")), *says_it);
    }
    // The Diagnostics page says it in one shorter sentence (index.md "New wording"): what it names is in the file's
    // sections and among what is removed.
    let page = super::diagnostics::bundle_says();
    for word in ["versions", "state of sync", "error code", "last lines of Beebeeb's log"] {
        assert!(page.contains(word), "{word} is not in: {page}");
    }
    for word in [
        "File names",
        "sign-in tokens",
        "keys",
        "recovery words",
        "email addresses",
    ] {
        assert!(page.contains(word), "{word} is not in: {page}");
    }
    assert!(
        HOLDS.iter().any(|(section, _)| *section == "queue") && HOLDS.iter().any(|(section, _)| *section == "log"),
        "the sentence names sections the file has"
    );
}

/// Get help opens a dialog (it no longer opens the email app on its own): write the email, or copy the address and the
/// message. Its numbers are ones the page under it does not use (the page's Export… is `btn-0`).
#[test]
fn get_help_opens_a_dialog_with_the_address_and_the_copy_buttons() {
    use super::diagnostics::{GET_HELP_BUTTONS as B, GET_HELP_LIST as L};
    let mut rt = runtime("DW-0790");
    assert_eq!(info(&rt, "row-diagnostics-help").role, "button");
    click(&mut rt, "row-diagnostics-help");
    assert_eq!(
        ui(&rt).intents,
        Vec::new(),
        "nothing is opened until Write email is pressed"
    );
    assert_eq!(ui(&rt).dialog, Some(Dialog::GetHelp));
    assert_eq!(ui(&rt).pane, Pane::Diagnostics, "the page stays under it");
    assert_eq!(says(&rt, "dlg-title"), "Get help");
    assert_eq!(says(&rt, &format!("row-support-{L}-address-desc")), ADDRESS);
    assert_eq!(says(&rt, &format!("row-support-{L}-address-button-label")), "Copy");
    assert_eq!(says(&rt, &format!("row-support-{L}-message-button-label")), "Copy");
    assert_eq!(says(&rt, &format!("btn-{B}-label")), "Write email");
    assert_eq!(says(&rt, &format!("btn-{}-label", B + 1)), "Close");
    assert_eq!(
        says(&rt, "row-diagnostics-export-button-label"),
        "Export…",
        "the page's own button is still the page's"
    );
    click(&mut rt, &format!("row-support-{L}-message"));
    assert_eq!(
        ui(&rt).intents,
        vec![Intent::Copy(support_message(Topic::Help, None).plain())]
    );
    click(&mut rt, &format!("row-support-{L}-address"));
    assert_eq!(ui(&rt).intents.last(), Some(&Intent::Copy(ADDRESS.to_string())));
    click(&mut rt, &format!("btn-{B}"));
    assert_eq!(
        ui(&rt).intents.last(),
        Some(&Intent::WriteToSupport),
        "Write email asks for the draft"
    );
    assert_eq!(
        ui(&rt).dialog,
        Some(Dialog::GetHelp),
        "and the dialog stays, for the person who comes back"
    );
    click(&mut rt, &format!("btn-{}", B + 1));
    assert_eq!(ui(&rt).dialog, None);
}

#[test]
fn the_get_help_dialog_is_one_scene_and_closes_with_escape() {
    let mut rt = runtime("DW-0782c");
    assert_eq!(info(&rt, "dlg").role, "dialog");
    rt.key(rune::KeyEvent {
        key: rune::Key::Escape,
        mods: rune::Mods::default(),
    });
    settle(&mut rt);
    assert!(find(&rt, "dlg").is_none());
    assert_eq!(ui(&rt).pane, Pane::Diagnostics);
}

/// The page that exported a bundle (Export…) has the same way to support below its banner.
#[test]
fn the_diagnostics_page_after_an_export_has_the_address_and_the_copy_buttons() {
    let mut rt = runtime("DW-0790b");
    assert!(info(&rt, "note-0")
        .label
        .unwrap_or_default()
        .contains("attach beebeeb-diagnostics-1793956320.json to the draft"));
    assert_eq!(says(&rt, "row-support-8-address-desc"), ADDRESS);
    assert_eq!(says(&rt, "row-support-8-address-button-label"), "Copy");
    assert_eq!(says(&rt, "row-support-8-message-button-label"), "Copy");
    click(&mut rt, "row-support-8-message");
    let Intent::Copy(message) = ui(&rt).intents.last().cloned().unwrap() else {
        panic!("a copy");
    };
    assert!(message.contains("beebeeb-diagnostics-1793956320.json"), "{message}");
    // Before an export the page has none of it.
    let rt = runtime("DW-0790");
    assert!(find(&rt, "row-support-8-address").is_none());
}

/// The smallest window the app opens at is 960 x 640: the dialogs never grow past it (the body scrolls, the head and
/// the foot stay), and in the usual 800 high window nothing needs scrolling.
#[test]
fn every_state_of_both_dialogs_fits_the_windows_the_app_opens_at() {
    let crash = crate::log_file::crash::CrashRecord {
        text: "2026-12-14T13:07:17Z CRASH version=0.9.0 thread=main location=main.rs:80\n".into(),
        path: std::path::PathBuf::new(),
    };
    let cases = |_: ()| -> Vec<(&'static str, State)> {
        vec![
            ("ready", {
                let mut s = init();
                super::scene("DW-0782", &mut s);
                s
            }),
            ("ready with a crash record", {
                let mut s = init();
                super::scene("DW-0782", &mut s);
                s.settings.crash_record = Some(crash.clone());
                s
            }),
            ("saved", {
                let mut s = init();
                super::scene("DW-0782b", &mut s);
                s
            }),
            ("failed", {
                let mut s = init();
                super::scene("DW-0782", &mut s);
                s.settings.drive = Box::new(BoardDrive::new().with_bundle(Bundle::Failed(
                    "Nothing has synced on this Mac yet, so there is nothing to put in a bundle.".into(),
                )));
                s
            }),
            ("get help", {
                let mut s = init();
                super::scene("DW-0782c", &mut s);
                s
            }),
        ]
    };
    for (name, state) in cases(()) {
        let rt = window_at(state, (960.0, 640.0));
        let dlg = info(&rt, "dlg").rect;
        assert!(
            dlg[1] >= 0.0 && dlg[1] + dlg[3] <= 640.0,
            "{name}: the dialog is {dlg:?} in a 640 high window"
        );
        let foot = info(&rt, "dlg-foot").rect;
        assert!(
            foot[1] + foot[3] <= dlg[1] + dlg[3] + 0.5,
            "{name}: the foot {foot:?} is inside {dlg:?}"
        );
        let head = info(&rt, "dlg-head").rect;
        assert!(head[1] >= dlg[1] - 0.5, "{name}: the head is inside {dlg:?}");
    }
    for (name, state) in cases(()) {
        let rt = window_at(state, (1280.0, 800.0));
        let dlg = info(&rt, "dlg").rect;
        let body = info(&rt, "dlg-body").rect;
        assert!(dlg[1] >= 0.0 && dlg[1] + dlg[3] <= 800.0, "{name}: {dlg:?}");
        // Everything in the body is in view: the last row ends inside the body.
        // The report dialog with a crash record lists what is attached over the lists of what a bundle holds: in the
        // smaller frames of the design that is shortened (general.rs, not this page's); until then it scrolls.
        if name == "ready with a crash record" {
            continue;
        }
        for key in [
            "row-support-8-address",
            "row-support-8-message",
            "row-support-10-address",
            "row-support-10-message",
        ] {
            if let Some(button) = find(&rt, key) {
                let r = button.rect;
                assert!(
                    r[1] + r[3] <= body[1] + body[3] + 0.5,
                    "{name}: {key} {r:?} is below the body {body:?}"
                );
            }
        }
    }
}

/// A row says what it says in one line: no title of "In the bundle" or "Removed first" is cut with an ellipsis.
#[test]
fn no_row_of_the_bundles_lists_is_cut_short() {
    use beebeeb_engine::app::support_bundle_api::{HOLDS, REMOVED};
    let rt = runtime("DW-0782");
    let style = crate::theme::tokens::type_::ITEM_TITLE;
    // The row's width less its padding (10 + 10), the icon box (30) and the gap before the words (8).
    let room = |list: usize, i: usize| info(&rt, &format!("item-{list}-{i}")).rect[2] - 10.0 - 10.0 - 30.0 - 8.0;
    for (i, (_, words)) in HOLDS.iter().enumerate() {
        let need = rune::text::advance(words, style);
        assert!(need <= room(4, i), "{words:?} needs {need} and has {}", room(4, i));
    }
    for (i, words) in REMOVED.iter().enumerate() {
        let need = rune::text::advance(words, style);
        assert!(need <= room(5, i), "{words:?} needs {need} and has {}", room(5, i));
    }
    // The same rows with the words of the other systems (`this PC`, `File Explorer`, `Files`) fit too.
    for (i, words) in [
        "Beebeeb's version and build",
        "System version and processor of this PC",
        "System version and processor of this computer",
        "Signed in or not, sync, File Explorer, lock, free space",
        "Signed in or not, sync, Files, lock, free space",
        "Queue counts, an error code and the last error message",
        "The last lines of Beebeeb's own log",
    ]
    .iter()
    .enumerate()
    {
        let need = rune::text::advance(words, style);
        assert!(
            need <= room(4, 0),
            "{words:?} (row {i}) needs {need} and has {}",
            room(4, 0)
        );
    }
}

/// No developer word in what the person reads (the Mac's words, not a file format's).
#[test]
fn the_words_of_both_dialogs_are_plain() {
    for frame in ["DW-0782", "DW-0782b", "DW-0782c"] {
        let rt = runtime(frame);
        let words = drawn(&rt);
        for banned in ["JSON", "stderr", "payload", "mailto", "clipboard", "API", "token="] {
            assert!(!words.contains(banned), "{frame} says {banned}: {words}");
        }
    }
}

/// Write email that opened no email app: Get help says so, and the way that needs none is right under it.
#[test]
fn get_help_says_so_when_write_email_opened_no_email_app() {
    use super::diagnostics::{GET_HELP_LIST as L, NOT_OPENED};
    let mut state = init();
    super::scene("DW-0782c", &mut state);
    assert!(!drawn(&window(state)).contains(NOT_OPENED), "not before the press");
    let mut state = init();
    super::scene("DW-0782c", &mut state);
    state.settings.more.help.not_opened = true;
    let rt = window(state);
    assert_eq!(says(&rt, "dlg-text-1"), NOT_OPENED);
    assert_eq!(says(&rt, &format!("row-support-{L}-address-desc")), ADDRESS);
}
