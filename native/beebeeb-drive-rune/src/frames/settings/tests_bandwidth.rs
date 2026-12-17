//! Tests of the Bandwidth pane (DW-0785 and its states) and the speed test (DW-0786 to d):
//! that each state is reached through the pane's own controls, what the controls do, the
//! names for assistive technology, and that the pane is the whole pane outside a scene.
//!
//! Input is scripted: keys and presses go through Rune's `Runtime`, as a person's would.

use super::bandwidth_data::{Bandwidth, Direction};
use super::{MenuKind, Pane};
use crate::shell::app::{Screen, SettingsPane};
use crate::shell::host;
use crate::{init, view, State};
use rune::{Env, Key, KeyEvent, Mods, Runtime};

/// The frame `frame`, in a window tall enough to show the whole pane.
fn runtime(frame: &str) -> Runtime<State> {
    let mut state = init();
    assert!(super::scene(frame, &mut state), "{frame} is a built frame");
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (958.0, 1100.0), env);
    rt.on_key = Some(host::on_key);
    rt.poll = Some(host::poll);
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

/// The app's own Bandwidth pane, opened from the settings sidebar: never a scene's crop.
fn opened() -> Runtime<State> {
    let mut rt = runtime("DW-0701");
    open_bandwidth(&mut rt);
    rt
}

/// Bandwidth is a sub-page of Sync and Finder now (no sidebar row of its own): reached by its route, as a link does.
fn open_bandwidth(rt: &mut Runtime<State>) {
    rt.update(|s, _| {
        host::dispatch(s, crate::shell::app::Event::OpenSettings(SettingsPane::Bandwidth));
    });
    settle(rt);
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

fn text(rt: &Runtime<State>, key: &str) -> String {
    info(rt, key).text.unwrap_or_default()
}

fn key(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

fn click(rt: &mut Runtime<State>, key: &str) {
    let r = info(rt, key).rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

/// Tab to the control keyed `target`, and press it with Enter.
fn press(rt: &mut Runtime<State>, target: &str) {
    super::tests_keys::tab_to(rt, target);
    key(rt, Key::Enter);
}

fn bandwidth(rt: &Runtime<State>) -> Bandwidth {
    rt.state.settings.drive.bandwidth()
}

#[test]
fn the_page_is_a_sub_page_of_sync_with_a_back_button_and_esc_goes_up() {
    let mut rt = opened();
    assert_eq!(rt.state.shell.app.screen(), Screen::Settings(SettingsPane::Bandwidth));
    assert_eq!(text(&rt, "set-title"), "Bandwidth");
    assert_eq!(info(&rt, "set-back").role, "button");
    for part in [
        "bw-now",
        "bw-chart",
        "bw-limits",
        "chart-plot",
        "bw-upload",
        "bw-download",
    ] {
        assert!(find(&rt, part).is_some(), "{part} is drawn");
    }
    assert!(find(&rt, "device-0").is_none(), "Your devices right now is not drawn");
    assert!(find(&rt, "btn-0").is_none(), "the speed test is not drawn");
    key(&mut rt, Key::Escape);
    assert_eq!(
        rt.state.settings.pane,
        Pane::Sync,
        "Esc goes up to Sync, not out of settings"
    );
    open_bandwidth(&mut rt);
    click(&mut rt, "set-back");
    assert_eq!(rt.state.settings.pane, Pane::Sync, "the back button goes up to Sync");
}

#[test]
fn every_row_of_limits_ends_at_minus_16_and_the_column_is_centred_and_at_most_720() {
    let rt = opened();
    let card = info(&rt, "bw-limits-card").rect;
    for row in ["bw-upload", "bw-download"] {
        let end = info(&rt, &format!("{row}-end")).rect;
        assert!(
            ((card[0] + card[2]) - (end[0] + end[2]) - 16.0).abs() < 0.6,
            "{row} ends at -16"
        );
        assert!(
            [44.0, 52.0].iter().any(|h| (info(&rt, row).rect[3] - h).abs() < 0.6),
            "{row} is 44 or 52 high"
        );
    }
    let col = info(&rt, "set-col").rect;
    assert!(col[2] <= 720.0 + 0.1);
}

#[test]
fn an_upload_limit_is_chosen_from_its_menu_and_set_back_to_no_limit() {
    let mut rt = opened();
    assert_eq!(bandwidth(&rt).upload_limit, None);
    click(&mut rt, "bw-upload");
    let upload = MenuKind::SpeedLimit(Direction::Upload);
    assert_eq!(rt.state.settings.menu.map(|m| (m.kind, m.hot)), Some((upload, 0)));
    assert_eq!(info(&rt, "menu-0").label.as_deref(), Some("Upload limit"));
    // Esc closes the menu and nothing changes; Esc did not leave the page.
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.settings.menu, None);
    assert_eq!(bandwidth(&rt).upload_limit, None);
    assert_eq!(rt.state.settings.pane, Pane::Bandwidth);
    // 1 Mbps.
    click(&mut rt, "bw-upload");
    click(&mut rt, "menu-0-item-1");
    assert_eq!(bandwidth(&rt).upload_limit, Some(1));
    assert_eq!(
        bandwidth(&rt).download_limit,
        None,
        "the other direction is not touched"
    );
    assert_eq!(text(&rt, "bw-upload-menu-label"), "1 Mbps");
    assert!(find(&rt, "fig-0-says").is_some());
    // And back to No limit.
    click(&mut rt, "bw-upload");
    click(&mut rt, "menu-0-item-0");
    assert_eq!(bandwidth(&rt).upload_limit, None);
    assert_eq!(text(&rt, "bw-upload-menu-label"), "No limit");
}

#[test]
fn a_saved_limit_that_is_no_preset_stays_until_another_is_chosen() {
    let mut state = init();
    assert!(super::scene("DW-0785", &mut state));
    state.settings.drive.set_speed_limit(Direction::Download, Some(7));
    assert_eq!(super::bandwidth::chosen(&state.settings, Direction::Download), None);
    state.settings.toggle_menu(MenuKind::SpeedLimit(Direction::Download));
    // Opening the menu changes nothing.
    assert_eq!(state.settings.drive.bandwidth().download_limit, Some(7));
    state.settings.choose(MenuKind::SpeedLimit(Direction::Download), 3);
    assert_eq!(state.settings.drive.bandwidth().download_limit, Some(5));
}

#[test]
fn nothing_moving_is_a_dash_and_a_new_pc_has_an_empty_card() {
    let mut state = init();
    assert!(super::scene("DW-0785b", &mut state));
    let idle = state.settings.drive.bandwidth();
    assert_eq!(idle.now, "Nothing is moving");
    assert!(idle.upload.speed.is_none() && idle.download.speed.is_none());
    let mut rt = runtime("DW-0785b");
    assert_eq!(text(&rt, "fig-0"), "\u{2014}");
    rt = runtime("DW-0785e");
    assert!(find(&rt, "bw-chart-empty").is_some());
    assert_eq!(text(&rt, "bw-chart-empty-what"), "Nothing recorded yet");
    assert!(find(&rt, "chart-plot").is_none());
}
