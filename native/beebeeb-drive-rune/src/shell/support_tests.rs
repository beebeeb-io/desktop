//! Writing to support with no email app set up (fa2-support, item 14), through the shell: Copy address and Copy message
//! put their text on the clipboard, Write email opens the draft with the versions in it, and the Help menu's Report a
//! problem opens the dialog that has both. With nobody signed in, or locked, the window may show no dialog: the menu
//! item asks the system's own question, which says the address and copies it (`shell::support_ask`).

use std::sync::Arc;

use rune::{Env, Runtime};

use crate::State;
use crate::engine_host::drive_settings::tools::{Topic, support_message};
use crate::engine_host::signin::OPENED;
use crate::frames::settings::{Dialog, go};
use crate::shell::actions::FixtureEngine;
use crate::shell::app::GateState;
use crate::shell::host::{Shell, poll};
use crate::shell::macos_menu::{Act, run};
use crate::shell::platform::PlatformError;
use crate::shell::platform::fake::FakePlatform;
use crate::shell::tray::TrayInputs;
use crate::shell::{registry, state, support_ask};

const ENV: Env = Env {
    system_dark: false,
    scale: 2.0,
};

fn runtime(engine: FixtureEngine) -> Runtime<State> {
    runtime_on(engine, Arc::new(FakePlatform::default()))
}

fn runtime_on(engine: FixtureEngine, platform: Arc<FakePlatform>) -> Runtime<State> {
    let state = state::init_with(Shell::fixture_on(Arc::new(engine), platform));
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

    click(&mut rt, "row-support-8-address");
    assert_eq!(clipboard_text(&clipboard).as_deref(), Some("support@beebeeb.io"));

    click(&mut rt, "row-support-8-message");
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
    click(&mut rt, "row-support-8-message");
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
    click(
        &mut rt,
        &format!(
            "row-support-{}-message",
            crate::frames::settings::diagnostics::GET_HELP_LIST
        ),
    );
    let copied = clipboard_text(&clipboard).unwrap();
    assert_eq!(copied, support_message(Topic::Help, None).plain());
}

#[test]
fn signed_in_the_help_menus_report_a_problem_opens_the_dialog() {
    OPENED.with(|o| o.borrow_mut().clear());
    let mut rt = runtime(FixtureEngine::ready());
    rt.update(|s, tx| run(Act::ReportProblem, s, tx));
    settle(&mut rt);
    assert_eq!(rt.state.settings.dialog, Some(Dialog::ReportProblem));
    assert!(
        opened().is_empty(),
        "no email app is opened by the menu any more: the dialog does it on its press"
    );
}

/// A platform whose question answers `answer` once.
fn answering(answer: Result<Option<usize>, PlatformError>) -> Arc<FakePlatform> {
    let platform = Arc::new(FakePlatform::default());
    platform.ask_answers.lock().unwrap().push_back(answer);
    platform
}

/// The menu item pressed at a gate that is not open, and the frames until the question was answered and taken.
fn report_a_problem_at(gate: FixtureEngine, platform: &Arc<FakePlatform>) -> Runtime<State> {
    OPENED.with(|o| o.borrow_mut().clear());
    let mut rt = runtime_on(gate, platform.clone());
    rt.update(|s, tx| run(Act::ReportProblem, s, tx));
    for _ in 0..400 {
        if !support_ask::is_open() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        rt.frame(0.3);
    }
    assert!(!support_ask::is_open(), "the question was answered and taken");
    rt
}

const DRAFT: &str = "mailto:support@beebeeb.io?subject=Beebeeb%20problem";

/// Item 14, run 5 of the real-app lane: with nobody signed in the menu item opened the email app and nothing else, so a
/// Mac with no mail account showed "Add Account" and never the address.
#[test]
fn with_no_one_signed_in_report_a_problem_asks_with_the_address_and_copy_address_copies_it() {
    let platform = answering(Ok(Some(1)));
    let mut rt = runtime_on(FixtureEngine::signed_out(), platform.clone());
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    OPENED.with(|o| o.borrow_mut().clear());
    rt.update(|s, tx| run(Act::ReportProblem, s, tx));
    for _ in 0..400 {
        if !support_ask::is_open() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        rt.frame(0.3);
    }
    let asks = platform.asks.lock().unwrap().clone();
    assert_eq!(asks.len(), 1, "one question");
    let (title, text, buttons) = &asks[0];
    assert_eq!(title, "Report a problem");
    assert!(text.contains("support@beebeeb.io"), "the address is said: {text}");
    assert_eq!(buttons, &["Write email", "Copy address", "Cancel"]);
    assert_eq!(clipboard_text(&clipboard).as_deref(), Some("support@beebeeb.io"));
    assert!(
        opened().is_empty(),
        "no email app unless the person asks for one: {:?}",
        opened()
    );
    assert_eq!(
        rt.state.settings.dialog, None,
        "no settings to show: the dialog is not left waiting"
    );
}

#[test]
fn write_email_in_the_question_opens_the_draft_as_the_menu_item_did_before() {
    let platform = answering(Ok(Some(0)));
    let _rt = report_a_problem_at(FixtureEngine::signed_out(), &platform);
    assert_eq!(opened(), vec![DRAFT.to_string()]);
}

#[test]
fn cancel_and_a_question_that_ends_with_no_button_do_nothing() {
    for answer in [Ok(Some(2)), Ok(None)] {
        let platform = answering(answer);
        let mut rt = runtime_on(FixtureEngine::signed_out(), platform.clone());
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        OPENED.with(|o| o.borrow_mut().clear());
        rt.update(|s, tx| run(Act::ReportProblem, s, tx));
        for _ in 0..400 {
            if !support_ask::is_open() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            rt.frame(0.3);
        }
        assert_eq!(platform.asks.lock().unwrap().len(), 1);
        assert!(opened().is_empty());
        assert_eq!(clipboard_text(&clipboard), None);
    }
}

/// Locked is the same: the lock screen shows no dialog either.
#[test]
fn locked_report_a_problem_asks_the_same_question() {
    let platform = answering(Ok(Some(0)));
    let locked = FixtureEngine::with(
        GateState::Locked,
        TrayInputs {
            signed_in: true,
            ..TrayInputs::default()
        },
    );
    let _rt = report_a_problem_at(locked, &platform);
    assert_eq!(platform.asks.lock().unwrap().len(), 1);
    assert_eq!(opened(), vec![DRAFT.to_string()]);
}

/// A system that cannot ask (no caller has one today: only a Mac has the menu bar) falls back to what the item did
/// before, so the item is never dead.
#[test]
fn where_the_system_cannot_ask_the_email_app_opens_as_before() {
    let platform = Arc::new(FakePlatform::unbuilt());
    let _rt = report_a_problem_at(FixtureEngine::signed_out(), &platform);
    assert_eq!(opened(), vec![DRAFT.to_string()]);
}

/// One question at a time: the item pressed again while the first is up asks no second one.
#[test]
fn a_second_press_while_the_question_is_up_asks_no_second_one() {
    let platform = answering(Ok(Some(2)));
    let mut rt = runtime_on(FixtureEngine::signed_out(), platform.clone());
    rt.update(|s, tx| {
        run(Act::ReportProblem, s, tx);
        run(Act::ReportProblem, s, tx);
    });
    for _ in 0..400 {
        if !support_ask::is_open() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        rt.frame(0.3);
    }
    assert_eq!(platform.asks.lock().unwrap().len(), 1);
}
