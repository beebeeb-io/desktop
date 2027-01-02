//! RC2-8: the window's keys from every section, and the menu buttons on the keyboard.
//! Ctrl+1…7 are the shell's (not only the Files window's); Enter on New, Sort and the account pill opens their menu;
//! Escape from New and Sort gives the keyboard back to the button; the switcher's arrows reach its last row.

use std::sync::Arc;

use rune::{Env, Key, KeyEvent, Mods, Runtime};

use super::super::actions::FixtureEngine;
use super::super::app::Screen;
use super::super::platform::fake::FakePlatform;
use super::super::registry;
use super::super::state;
use super::*;
use crate::frames::account::switcher::{self, Listed, Switcher};
use crate::frames::files::MenuKind;

const ENV: Env = Env {
    system_dark: false,
    scale: 2.0,
};

fn fixture() -> Runtime<State> {
    let engine = Arc::new(FixtureEngine::ready());
    let platform = Arc::new(FakePlatform::default());
    let mut rt = Runtime::new(
        state::init_with(Shell::fixture_on(engine, platform)),
        registry::view,
        (1280.0, 800.0),
        ENV,
    );
    rt.on_key = Some(on_key);
    rt.poll = Some(poll);
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<State>) {
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
}

fn press(rt: &mut Runtime<State>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    settle(rt);
}

fn ctrl() -> Mods {
    Mods {
        cmd: true,
        ctrl: true,
        ..Mods::default()
    }
}

fn focus(rt: &mut Runtime<State>, key: &'static str) {
    rt.update(|_, tx| tx.focus(key, true));
    settle(rt);
    assert_eq!(focused(rt).as_deref(), Some(key), "{key} takes the keyboard");
}

fn focused(rt: &Runtime<State>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

fn menu(rt: &Runtime<State>) -> Option<MenuKind> {
    rt.state.actions.menu.map(|open| open.kind)
}

/// Where the window starts each run: every section, Settings and Account.
fn starts() -> Vec<(&'static str, Event)> {
    let mut starts: Vec<(&'static str, Event)> = Section::ALL
        .iter()
        .map(|&section| (section.label(), Event::Navigate(Route::section(section))))
        .collect();
    starts.push(("Settings", Event::OpenSettings(SettingsPane::General)));
    starts.push(("Account", Event::OpenSettings(SettingsPane::Account)));
    starts
}

#[test]
fn rc2_keys_ctrl_3_goes_to_photos_from_trash_settings_and_account() {
    let mut rt = fixture();
    for (name, event) in starts() {
        rt.update(|s, _| {
            dispatch(s, event.clone());
        });
        settle(&mut rt);
        press(&mut rt, Key::Command('3'), ctrl());
        assert_eq!(
            rt.state.shell.app.screen(),
            Screen::Drive(Route::section(Section::Photos)),
            "Ctrl+3 from {name}"
        );
    }
}

#[test]
fn rc2_keys_ctrl_1_to_7_reach_every_section_from_every_section() {
    let mut rt = fixture();
    for (name, event) in starts() {
        for (n, &section) in Section::ALL.iter().enumerate() {
            rt.update(|s, _| {
                dispatch(s, event.clone());
            });
            settle(&mut rt);
            let digit = char::from(b'1' + n as u8);
            press(&mut rt, Key::Command(digit), ctrl());
            assert_eq!(
                rt.state.shell.app.screen(),
                Screen::Drive(Route::section(section)),
                "Ctrl+{digit} from {name}"
            );
        }
    }
}

#[test]
fn rc2_keys_an_open_menu_keeps_ctrl_digits() {
    let mut rt = fixture();
    rt.update(|s, _| s.toggle_menu(MenuKind::Sort));
    settle(&mut rt);
    press(&mut rt, Key::Command('3'), ctrl());
    assert_eq!(
        rt.state.shell.app.screen(),
        Screen::Drive(Route::section(Section::Files)),
        "an open menu is modal"
    );
}

#[test]
fn rc2_keys_enter_on_new_opens_it_and_esc_returns_to_it() {
    let mut rt = fixture();
    focus(&mut rt, "new-btn");
    press(&mut rt, Key::Enter, Mods::default());
    assert_eq!(menu(&rt), Some(MenuKind::New), "Enter on New opens its menu");
    press(&mut rt, Key::Escape, Mods::default());
    assert_eq!(menu(&rt), None, "Esc closes it");
    assert_eq!(
        focused(&rt).as_deref(),
        Some("new-btn"),
        "Esc gives the keyboard back to New"
    );
}

#[test]
fn rc2_keys_enter_on_sort_opens_it_and_esc_returns_to_it() {
    let mut rt = fixture();
    focus(&mut rt, "sort-btn");
    press(&mut rt, Key::Enter, Mods::default());
    assert_eq!(menu(&rt), Some(MenuKind::Sort), "Enter on Sort opens its menu");
    press(&mut rt, Key::Escape, Mods::default());
    assert_eq!(menu(&rt), None, "Esc closes it");
    assert_eq!(
        focused(&rt).as_deref(),
        Some("sort-btn"),
        "Esc gives the keyboard back to Sort"
    );
}

/// Two accounts on this PC: the current one, and one to switch to.
struct TwoAccounts;

impl Switcher for TwoAccounts {
    fn accounts(&self) -> Vec<Listed> {
        vec![
            Listed {
                id: "a".into(),
                email: "anna@example.eu".into(),
                current: true,
            },
            Listed {
                id: "b".into(),
                email: "bram@example.eu".into(),
                current: false,
            },
        ]
    }
    fn switch_to(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn add_another(&self) -> Result<(), String> {
        Ok(())
    }
    fn sign_out(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn rc2_keys_the_switcher_opens_with_enter_and_its_arrows_reach_the_last_row() {
    let _list = switcher_list();
    switcher::install(Arc::new(TwoAccounts));
    let mut rt = fixture();
    assert!(rt.find("account-pill").is_some(), "the pill shows");
    focus(&mut rt, "account-pill");
    press(&mut rt, Key::Enter, Mods::default());
    assert!(switcher::is_open(), "Enter on the pill opens the switcher");
    // The list is read off the window's thread.
    let read = std::time::Instant::now();
    while rt.find("switcher-account-1").is_none() && read.elapsed() < std::time::Duration::from_secs(5) {
        std::thread::sleep(std::time::Duration::from_millis(10));
        settle(&mut rt);
    }
    press(&mut rt, Key::Down, Mods::default());
    let first = focused(&rt);
    assert!(
        first.as_deref().is_some_and(|key| key.starts_with("switcher-")),
        "Down from the pill goes into the list: {first:?}"
    );
    let mut seen = vec![first.clone()];
    for _ in 0..4 {
        press(&mut rt, Key::Down, Mods::default());
        seen.push(focused(&rt));
    }
    assert!(
        seen.iter().any(|key| key.as_deref() == Some("switcher-add")),
        "the arrows reach Add another account: {seen:?}"
    );
    press(&mut rt, Key::Escape, Mods::default());
    assert!(!switcher::is_open(), "Esc closes the switcher");
    assert_eq!(
        focused(&rt).as_deref(),
        Some("account-pill"),
        "and gives the keyboard back to the pill"
    );
}

// ---- ⌘⌫ on a Mac ----

fn cmd() -> Mods {
    Mods {
        cmd: true,
        logo: true,
        ..Mods::default()
    }
}

fn backspace(mods: Mods) -> KeyEvent {
    KeyEvent {
        key: Key::Backspace,
        mods,
    }
}

#[test]
fn cmd_backspace_is_a_plain_delete_on_a_mac_only() {
    let delete = trash_key(&backspace(cmd()), true).expect("⌘⌫ is Move to Trash");
    assert_eq!((delete.key.clone(), delete.mods), (Key::Delete, Mods::default()));
    assert!(trash_key(&backspace(cmd()), false).is_none(), "not a Mac");
    assert!(trash_key(&backspace(ctrl()), true).is_none(), "Cmd alone, not with Ctrl");
    for mods in [
        Mods::default(),
        Mods { shift: true, ..cmd() },
        Mods { alt: true, ..cmd() },
    ] {
        assert!(trash_key(&backspace(mods), true).is_none(), "{mods:?}");
    }
    let other = KeyEvent {
        key: Key::Enter,
        mods: cmd(),
    };
    assert!(trash_key(&other, true).is_none());
}

#[test]
fn a_list_is_in_front_only_with_nothing_over_it() {
    let _list = switcher_list();
    let mut rt = fixture();
    for section in Section::ALL {
        dispatch(&mut rt.state, Event::Navigate(Route::section(section)));
        let takes_delete = !matches!(section, Section::SyncHistory | Section::AvailableOffline);
        assert_eq!(list_in_front(&rt.state), takes_delete, "{}", section.label());
    }
    dispatch(&mut rt.state, Event::OpenSettings(SettingsPane::General));
    assert!(!list_in_front(&rt.state), "Settings");
    dispatch(&mut rt.state, Event::Navigate(Route::section(Section::Files)));
    rt.state.toggle_menu(MenuKind::Sort);
    assert!(!list_in_front(&rt.state), "an open menu");
    rt.state.toggle_menu(MenuKind::Sort);
    assert!(list_in_front(&rt.state));
    dispatch(&mut rt.state, Event::OpenDialog(Dialog::Shortcuts));
    assert!(!list_in_front(&rt.state), "a dialog");
}

/// The account switcher's list is one per process: a test that opens it, or that needs it closed, holds this.
static SWITCHER_LIST: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn switcher_list() -> std::sync::MutexGuard<'static, ()> {
    SWITCHER_LIST.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What a key did to the Files window: the folder, how deep Back goes, the toast, and the selection.
#[cfg(target_os = "macos")]
fn left(rt: &Runtime<State>) -> (Option<String>, usize, String, Vec<usize>) {
    let s = &rt.state;
    (
        s.listing.folder.id.clone(),
        s.files.back.len(),
        format!("{:?}", s.actions.toast),
        s.selected_rows(),
    )
}

/// The whole way in, with focus on the list (its own handler first) and nowhere (the shell's alone).
#[cfg(target_os = "macos")]
#[test]
fn cmd_backspace_in_files_does_what_delete_does_and_never_goes_back() {
    let _list = switcher_list();
    let run = |key: Key, mods: Mods, on_the_list: bool| {
        let mut rt = fixture();
        let folder = rt.state.listing.items.iter().find(|i| i.name == "Lisbon trip").map(|i| i.id.clone());
        assert!(folder.is_some(), "the premise: the sample's folder");
        rt.update(move |s, _| s.open_folder(folder));
        settle(&mut rt);
        rt.update(|s, _| s.select_only(0));
        settle(&mut rt);
        if on_the_list {
            focus(&mut rt, "rows");
        } else {
            rt.update(|_, tx| tx.blur());
            settle(&mut rt);
            assert!(focused(&rt).is_none(), "the premise: focus is nowhere");
        }
        let before = left(&rt);
        press(&mut rt, key, mods);
        (before, left(&rt))
    };
    for on_the_list in [true, false] {
        let (before, by_cmd) = run(Key::Backspace, cmd(), on_the_list);
        let (_, by_delete) = run(Key::Delete, Mods::default(), on_the_list);
        assert_eq!(by_cmd, by_delete, "on the list: {on_the_list}");
        assert_ne!(by_cmd, before, "something was moved");
        assert_eq!((&by_cmd.0, by_cmd.1), (&before.0, before.1), "the folder stays");
        let (_, by_backspace) = run(Key::Backspace, Mods::default(), on_the_list);
        assert_eq!(by_backspace.1, before.1 - 1, "Backspace alone is back");
    }
}

/// An empty field keeps the key: nothing behind it is moved.
#[cfg(target_os = "macos")]
#[test]
fn cmd_backspace_in_an_empty_field_moves_nothing() {
    let _list = switcher_list();
    let mut rt = fixture();
    rt.update(|s, _| s.select_only(0));
    focus(&mut rt, crate::ui::keys::SEARCH_KEY);
    let before = left(&rt);
    press(&mut rt, Key::Backspace, cmd());
    assert_eq!(left(&rt), before);
}
