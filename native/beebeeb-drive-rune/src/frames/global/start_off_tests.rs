//! The line in Files that Beebeeb doesn't open at login (`start_off`): what it says, its button and its cross, that it
//! gives way to every other banner and to the first load, and when it counts as seen.

use std::sync::{Arc, Mutex};

use rune::{Key, Runtime};

use super::source::board;
use super::tests::{find, focused, info, press, runtime_of, tab_to};
use super::{BannerKind, GlobalFixture, GlobalStatus, Ui, start_off};
use crate::frames::settings::drive::{BoardDrive, DriveSettings, Insights, Kept, Storage, SyncPane};
use crate::shell::app::{Event, SettingsPane};
use crate::{State, init};

type Calls = Arc<Mutex<Vec<&'static str>>>;

/// The board's settings with the line to say, and every call about it.
struct Said {
    inner: BoardDrive,
    note: Option<&'static str>,
    calls: Calls,
}

impl Said {
    fn call(&self, name: &'static str) {
        self.calls.lock().unwrap().push(name);
    }
}

impl DriveSettings for Said {
    fn start_note(&self) -> Option<&'static str> {
        self.note
    }
    fn start_note_unseen(&self) -> bool {
        self.note.is_some() && !self.calls.lock().unwrap().contains(&"shown")
    }
    fn start_note_shown(&mut self) {
        self.call("shown");
    }
    fn turn_start_on(&mut self) {
        self.call("turn on");
        self.note = None;
    }
    fn close_start_note(&mut self) {
        self.call("close");
        self.note = None;
    }
    fn storage(&self) -> Storage {
        self.inner.storage()
    }
    fn set_limit(&mut self, which: Kept, gb: u32) {
        self.inner.set_limit(which, gb);
    }
    fn clear(&mut self, which: Kept) {
        self.inner.clear(which);
    }
    fn sync(&self) -> SyncPane {
        self.inner.sync()
    }
    fn set_open_at_login(&mut self, on: bool) {
        self.inner.set_open_at_login(on);
    }
    fn set_paused(&mut self, paused: bool) {
        self.inner.set_paused(paused);
    }
    fn sync_anyway(&mut self) {
        self.inner.sync_anyway();
    }
    fn repair(&mut self) {
        self.inner.repair();
    }
    fn turn_off_explorer(&mut self) {
        self.inner.turn_off_explorer();
    }
    fn insights(&self) -> &Insights {
        self.inner.insights()
    }
    fn reload_insights(&mut self) {
        self.inner.reload_insights();
    }
}

/// Files with the line to say, and `status` behind the window.
fn state_with(status: GlobalStatus) -> (State, Calls) {
    let calls = Calls::default();
    let mut state = init();
    state.global = Ui::new(Box::new(GlobalFixture::of(status)));
    state.settings.drive = Box::new(Said {
        inner: BoardDrive::new(),
        note: Some(start_off::WORDS),
        calls: calls.clone(),
    });
    (state, calls)
}

fn window() -> (Runtime<State>, Calls) {
    let (state, calls) = state_with(GlobalStatus::default());
    (runtime_of(state), calls)
}

fn kind(s: &State) -> Option<BannerKind> {
    s.banner().map(|(kind, _)| kind)
}

#[test]
fn the_line_has_its_words_one_button_and_a_cross() {
    let (rt, _) = window();
    assert_eq!(kind(&rt.state), Some(BannerKind::StartOff));
    assert_eq!(BannerKind::ORDER.last(), Some(&BannerKind::StartOff));
    assert_eq!(info(&rt, "banner").label.as_deref(), Some(start_off::WORDS));
    assert_eq!(info(&rt, "banner-action").label.as_deref(), Some("Turn on"));
    assert!(find(&rt, "banner-dismiss").is_some());
    let buttons = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "button" && !e.exiting)
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("banner-")))
        .count();
    assert_eq!(buttons, 2, "Turn on and the cross");
}

#[test]
fn turn_on_and_the_cross_each_do_their_one_thing_and_the_list_has_the_keyboard() {
    for (control, call) in [("banner-action", "turn on"), ("banner-dismiss", "close")] {
        let (mut rt, calls) = window();
        tab_to(&mut rt, control);
        press(&mut rt, Key::Enter);
        let made: Vec<_> = calls.lock().unwrap().iter().copied().filter(|c| *c != "shown").collect();
        assert_eq!(made, [call]);
        assert!(find(&rt, "banner").is_none(), "{control}: the line is gone");
        assert_eq!(focused(&rt).as_deref(), Some("rows"), "{control}");
        assert!(rt.state.global.intents.is_empty(), "{control}: no frame is asked for");
    }
}

#[test]
fn it_gives_way_to_what_is_wrong_and_to_the_first_load_and_was_not_seen_then() {
    let problem = GlobalStatus {
        sync_problems: 1,
        ..GlobalStatus::default()
    };
    for (status, shown) in [
        (problem, Some(BannerKind::SyncProblem)),
        (board::offline(), Some(BannerKind::Offline)),
        (board::loading(), None),
    ] {
        let (mut state, calls) = state_with(status);
        assert_eq!(kind(&state), shown);
        start_off::seen(&mut state);
        assert!(calls.lock().unwrap().is_empty(), "{shown:?}");
    }
}

#[test]
fn it_is_seen_once_files_shows_it_and_not_behind_settings() {
    let (mut state, calls) = state_with(GlobalStatus::default());
    crate::shell::host::dispatch(&mut state, Event::OpenSettings(SettingsPane::Storage));
    start_off::seen(&mut state);
    assert!(calls.lock().unwrap().is_empty(), "Settings is what shows");

    let (mut state, calls) = state_with(GlobalStatus::default());
    start_off::seen(&mut state);
    start_off::seen(&mut state);
    assert_eq!(*calls.lock().unwrap(), ["shown"]);
}
