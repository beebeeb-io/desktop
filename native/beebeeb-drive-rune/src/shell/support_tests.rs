//! Writing to support with no email app set up (fa2-support, item 14), through the shell: Copy address and Copy message
//! put their text on the clipboard, Write email opens the draft with the versions in it, and the Help menu's Report a
//! problem opens the dialog that has both.

use std::sync::Arc;

use rune::{Env, Runtime};

use crate::State;
use crate::engine_host::drive_settings::tools::{Topic, support_message};
use crate::engine_host::signin::OPENED;
use crate::frames::settings::{Dialog, go};
use crate::shell::actions::FixtureEngine;
use crate::shell::host::{Shell, poll};
use crate::shell::macos_menu::{Act, run};
use crate::shell::platform::fake::FakePlatform;
use crate::shell::{registry, state};

const ENV: Env = Env {
    system_dark: false,
    scale: 2.0,
};

fn runtime(engine: FixtureEngine) -> Runtime<State> {
    let state = state::init_with(Shell::fixture_on(Arc::new(engine), Arc::new(FakePlatform::default())));
    let mut rt = Runtime::new(state, registry::view, (1280.0, 800.0), ENV);
    rt.poll = Some(poll);
    super::poll_drains_for_this_test();
    rt.frame(0.0);
    rt
}

fn opened() -> Vec<String> {
    OPENED.with(|o| o.borrow().clone())
}

fn settle(rt: &mut Runtime<State>) {
    for _ in 0..4 {
        rt.frame(0.05);
    }
    rt.settle_all();
    rt.frame(0.016);
}

fn click(rt: &mut Runtime<State>, key: &str) {
    let e = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("no {key}"));
    let r = e.rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn clipboard_text(clipboard: &rune::clipboard::MemoryClipboard) -> Option<String> {
    clipboard.text().map(|t| t.to_string())
}

#[test]
fn copy_address_and_copy_message_put_their_text_on_the_clipboard() {
    let mut rt = runtime(FixtureEngine::ready());
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.update(|s, _| go(s, "DW-0782"));
    settle(&mut rt);
    assert_eq!(rt.state.settings.dialog, Some(Dialog::ReportProblem));

    click(&mut rt, "btn-2");
    assert_eq!(clipboard_text(&clipboard).as_deref(), Some("support@beebeeb.io"));

    click(&mut rt, "btn-3");
    let message = clipboard_text(&clipboard).expect("the message is on the clipboard");
    assert_eq!(message, support_message(Topic::Problem, None).plain());
    assert!(
        message.contains("macOS") || message.contains("Windows") || message.contains("Linux"),
        "{message}"
    );
    assert!(message.contains("[Attach the support bundle file"), "{message}");

    // After the save the message names the file, and Done leaves no stale "Copied" behind the page.
    click(&mut rt, "btn-0");
    assert_eq!(
        rt.state.settings.dialog,
        Some(Dialog::ReportProblem),
        "the dialog stays after the press"
    );
    click(&mut rt, "btn-3");
    let message = clipboard_text(&clipboard).unwrap();
    assert!(message.contains("beebeeb-diagnostics-1793956320.json"), "{message}");
    click(&mut rt, "btn-0");
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(
        rt.state.settings.toast, None,
        "the 'Copied' the copies asked for does not wait on the page"
    );
}

#[test]
fn write_email_in_get_help_opens_the_draft_with_the_versions_in_it() {
    OPENED.with(|o| o.borrow_mut().clear());
    let mut rt = runtime(FixtureEngine::ready());
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.update(|s, _| go(s, "DW-0782c"));
    settle(&mut rt);
    assert_eq!(rt.state.settings.dialog, Some(Dialog::GetHelp));
    let first = crate::frames::settings::diagnostics::GET_HELP_BUTTONS;
    click(&mut rt, &format!("btn-{first}"));
    let draft = support_message(Topic::Help, None).mailto();
    assert_eq!(opened(), vec![draft.clone()]);
    assert!(
        draft.starts_with("mailto:support@beebeeb.io?subject=Help%20with%20Beebeeb&body="),
        "{draft}"
    );
    // The dialog is still there for the person who comes back from "Add Account": they copy the same message.
    assert_eq!(rt.state.settings.dialog, Some(Dialog::GetHelp));
    click(&mut rt, &format!("btn-{}", first + 3));
    let copied = clipboard_text(&clipboard).unwrap();
    assert_eq!(copied, support_message(Topic::Help, None).plain());
}

#[test]
fn the_help_menus_report_a_problem_opens_the_dialog_and_with_no_one_signed_in_the_email_app() {
    OPENED.with(|o| o.borrow_mut().clear());
    let mut rt = runtime(FixtureEngine::ready());
    rt.update(|s, tx| run(Act::ReportProblem, s, tx));
    settle(&mut rt);
    assert_eq!(rt.state.settings.dialog, Some(Dialog::ReportProblem));
    assert!(
        opened().is_empty(),
        "no email app is opened by the menu any more: the dialog does it on its press"
    );

    OPENED.with(|o| o.borrow_mut().clear());
    let mut rt = runtime(FixtureEngine::signed_out());
    rt.update(|s, tx| run(Act::ReportProblem, s, tx));
    assert_eq!(
        rt.state.settings.dialog, None,
        "no settings to show: the dialog is not left waiting"
    );
    assert_eq!(
        opened(),
        vec!["mailto:support@beebeeb.io?subject=Beebeeb%20problem".to_string()]
    );
}
