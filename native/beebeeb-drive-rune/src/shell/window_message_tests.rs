//! The message over a window that draws none of its own: where it shows, what it says, and that the frame behind
//! stays as it was.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{Env, Key, KeyEvent, Mods, Runtime};

use super::actions::FixtureEngine;
use super::app::{Event, GateState, Intent, Route, Section, SettingsPane};
use super::host::{Shell, dispatch, on_key, on_menu, request};
use super::platform::fake::FakePlatform;
use super::tray::{MenuAction, TrayInputs};
use super::{registry, state};
use crate::State;
use crate::frames::files::Toast;
use crate::frames::files::source::{Action, ActionError};

const ENV: Env = Env {
    system_dark: false,
    scale: 2.0,
};
const REFUSED: Toast = Toast::Failed(Action::OpenInFileExplorer, ActionError::Unavailable);

/// No poll: it would end a message that was set by hand.
fn runtime(state: State) -> Runtime<State> {
    let mut rt = Runtime::new(state, registry::view, (1280.0, 800.0), ENV);
    rt.on_key = Some(on_key);
    rt.poll = None;
    settle(&mut rt);
    rt
}

fn window() -> Runtime<State> {
    runtime(state::init_with(Shell::fixture_on(
        Arc::new(FixtureEngine::ready()),
        Arc::new(FakePlatform::default()),
    )))
}

fn settle(rt: &mut Runtime<State>) {
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
}

fn go(rt: &mut Runtime<State>, section: Section) {
    rt.update(|s, _| {
        dispatch(s, Event::Navigate(Route::section(section)));
    });
    settle(rt);
}

fn open_settings(rt: &mut Runtime<State>) {
    rt.update(|s, _| {
        request(s, Intent::Settings(SettingsPane::General));
    });
    settle(rt);
}

fn say(rt: &mut Runtime<State>, toast: Toast) {
    rt.update(|s, _| {
        s.actions.toast = Some(toast);
        s.actions.toast_until = Some(Instant::now() + Duration::from_secs(60));
    });
    settle(rt);
}

/// The words and the role of each message of this module that is drawn.
fn drawn(rt: &Runtime<State>) -> Vec<(String, String)> {
    let elements: Vec<_> = rt.elements().into_iter().filter(|e| !e.exiting).collect();
    let words = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("window-message-text"))
        .and_then(|e| e.text.clone())
        .unwrap_or_default();
    elements
        .iter()
        .filter(|e| e.key.as_deref() == Some("window-message"))
        .map(|e| (words.to_string(), e.role.to_string()))
        .collect()
}

fn focused(rt: &Runtime<State>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key.map(|key| key.to_string()))
}

#[test]
fn a_copied_link_is_said_over_shared_and_left_to_files_and_photos() {
    let mut rt = window();
    say(&mut rt, Toast::LinkCopied);
    assert!(drawn(&rt).is_empty(), "Files draws its own");
    go(&mut rt, Section::Shared);
    say(&mut rt, Toast::LinkCopied);
    assert_eq!(drawn(&rt), vec![("Link copied".to_string(), "status".to_string())]);
    go(&mut rt, Section::Photos);
    say(&mut rt, Toast::LinkCopied);
    assert!(drawn(&rt).is_empty(), "Photos says it itself");
}

#[test]
fn a_refusal_is_said_over_settings_unless_settings_says_something() {
    let mut rt = window();
    open_settings(&mut rt);
    say(&mut rt, REFUSED);
    let words = Toast::failure(Action::OpenInFileExplorer, ActionError::Unavailable);
    assert_eq!(drawn(&rt), vec![(words, "alert".to_string())]);
    rt.update(|s, _| s.settings.toast = Some("Could not open that page"));
    settle(&mut rt);
    assert!(drawn(&rt).is_empty(), "the pane's own toast");
    rt.update(|s, _| {
        s.settings.toast = None;
        s.settings.said = Some("Freed up space".into());
    });
    settle(&mut rt);
    assert!(drawn(&rt).is_empty(), "the pane's own figures");
}

#[test]
fn a_message_that_is_only_files_own_is_drawn_nowhere() {
    let mut rt = window();
    for section in [Section::Files, Section::Shared, Section::Photos] {
        go(&mut rt, section);
        say(&mut rt, Toast::OnlyYours);
        assert!(drawn(&rt).is_empty(), "{section:?}");
    }
    open_settings(&mut rt);
    say(&mut rt, Toast::OnlyYours);
    assert!(drawn(&rt).is_empty(), "Settings");
}

#[test]
fn nothing_is_said_over_a_lock_screen() {
    let mut rt = window();
    go(&mut rt, Section::Shared);
    rt.update(|s, _| {
        dispatch(s, Event::Gate(GateState::Locked));
    });
    say(&mut rt, REFUSED);
    assert!(drawn(&rt).is_empty());
}

#[test]
fn the_frame_behind_keeps_its_key_and_its_focus() {
    let mut rt = window();
    go(&mut rt, Section::Shared);
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    settle(&mut rt);
    let before = focused(&rt);
    assert!(before.is_some(), "something in the frame has the focus");
    say(&mut rt, Toast::LinkCopied);
    assert!(rt.find("window-with-message").is_some());
    assert_eq!(focused(&rt), before);
    rt.update(|s, _| s.actions.toast_until = Some(Instant::now()));
    settle(&mut rt);
    assert!(drawn(&rt).is_empty());
    assert!(rt.find("window-with-message").is_some());
    assert_eq!(focused(&rt), before);
}

#[test]
fn a_folder_that_does_not_open_from_the_menu_is_said_in_the_window() {
    let engine = Arc::new(FixtureEngine::with(
        GateState::Ready,
        TrayInputs {
            signed_in: true,
            explorer_ready: false,
            ..TrayInputs::default()
        },
    ));
    let mut rt = runtime(state::init_with(Shell::fixture_on(
        engine,
        Arc::new(FakePlatform::default()),
    )));
    rt.update(|s, tx| on_menu(s, MenuAction::OpenInFileExplorer, tx));
    assert_eq!(rt.state.live_toast(), Some(REFUSED));
}
