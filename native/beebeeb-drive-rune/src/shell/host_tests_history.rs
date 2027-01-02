//! Fix-all 2, item 10: the Mac's View menu (⌘[, ⌘], ⌘↑) takes the step of the toolbar's own arrow, in the shell's runtime.
//!
//! The real app's ⌘[ did nothing in a folder: the menu's Back walked the shell's route history, which has no step while
//! the Files window only opens folders, and the toolbar's arrow walks the folders. Each test here runs the same
//! scenario twice, once by the arrow (or the crumb) and once by the menu item's action, and compares what the window
//! ends in; and the menu's on/off is compared with the arrow's, state by state.

use super::*;
use crate::shell::history::{self, Nav};
use crate::shell::macos_menu::{self, Act};

fn click(rt: &mut Runtime<State>, key: &str) {
    let e = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("no element keyed {key}"));
    let (x, y) = (e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

/// Where the Files window is: the folder shown, the folders Back would go to and the ones Forward would.
fn place(s: &State) -> (Option<String>, Vec<Option<String>>, Vec<Option<String>>) {
    (
        s.listing.folder.id.clone(),
        s.files.back.clone(),
        s.actions.forward.clone(),
    )
}

/// A folder of the one shown that the sample can list (not Backups, which is a section of its own).
fn a_folder(s: &State) -> String {
    let backups = s.actions.source.backups_root();
    s.listing
        .items
        .iter()
        .filter(|item| item.is_folder && !item.is_protected && backups.as_deref() != Some(item.id.as_str()))
        .find(|item| s.source.list(Some(&item.id)).is_ok())
        .map(|item| item.id.clone())
        .expect("a folder in the sample")
}

/// The window opens a folder of the top (as Enter on it does).
fn into_a_folder(rt: &mut Runtime<State>) {
    let id = a_folder(&rt.state);
    rt.update(|s, _| s.open_folder(Some(id)));
    settle(rt);
    assert!(!rt.state.files.back.is_empty(), "the premise: a folder is open");
}

/// What a press on the menu item does (the key equivalent runs this action).
fn menu(rt: &mut Runtime<State>, act: Act) {
    rt.update(|s, tx| macos_menu::run(act, s, tx));
    settle(rt);
}

/// The toolbar's arrows as the window draws them: (Back, Forward) live. An arrow that is off is not focusable
/// (`ui::toolbar::tool_button`: `ToolState::Off` is disabled and takes no focus).
fn arrows(rt: &Runtime<State>) -> (bool, bool) {
    let live = |key: &str| {
        let found = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting);
        found.unwrap_or_else(|| panic!("no element keyed {key}")).focusable
    };
    (live("back"), live("forward"))
}

#[test]
fn the_menus_back_goes_out_of_a_folder_as_the_toolbars_arrow_does() {
    let (_, _, mut by_menu) = fixture();
    let (_, _, mut by_arrow) = fixture();
    into_a_folder(&mut by_menu);
    into_a_folder(&mut by_arrow);
    let inside = place(&by_menu.state);

    menu(&mut by_menu, Act::Back);
    click(&mut by_arrow, "back");

    assert_ne!(place(&by_menu.state), inside, "the window left the folder");
    assert_eq!(place(&by_menu.state), place(&by_arrow.state), "where the arrow goes");
    assert!(by_menu.state.files.back.is_empty(), "back at the top");
    assert!(
        !by_menu.state.actions.forward.is_empty(),
        "and Forward has the folder to go to"
    );
}

#[test]
fn the_menus_forward_and_enclosing_folder_do_what_the_arrow_and_the_crumb_do() {
    let (_, _, mut by_menu) = fixture();
    let (_, _, mut by_arrow) = fixture();
    into_a_folder(&mut by_menu);
    into_a_folder(&mut by_arrow);

    menu(&mut by_menu, Act::Back);
    click(&mut by_arrow, "back");
    menu(&mut by_menu, Act::Forward);
    click(&mut by_arrow, "forward");
    assert_eq!(
        place(&by_menu.state),
        place(&by_arrow.state),
        "Forward goes back into the folder"
    );
    assert!(!by_menu.state.files.back.is_empty());

    // The enclosing folder: the crumb above the one shown.
    menu(&mut by_menu, Act::EnclosingFolder);
    click(&mut by_arrow, "crumb-0");
    assert_eq!(place(&by_menu.state), place(&by_arrow.state), "the folder above");
    assert_eq!(by_menu.state.listing.folder.id, None, "the top");
}

/// The menu's three items are on exactly when the toolbar's arrows are (and Enclosing Folder when the title has a path):
/// at the top, inside a folder, after Back (Forward is live) and after Forward again.
#[test]
fn the_menu_items_are_on_as_the_toolbars_arrows_are() {
    let (_, _, mut rt) = fixture();
    let check = |rt: &Runtime<State>, when: &str| {
        let nav = history::nav(&rt.state);
        assert_eq!((nav.back, nav.forward), arrows(rt), "{when}: the arrows");
        assert_eq!(nav.up, rt.state.listing.path.len() >= 2, "{when}: a folder above");
        assert_eq!(macos_menu::is_on(Act::Back, nav), nav.back);
        assert_eq!(macos_menu::is_on(Act::Forward, nav), nav.forward);
        assert_eq!(macos_menu::is_on(Act::EnclosingFolder, nav), nav.up);
    };
    check(&rt, "at the top");
    assert_eq!(history::nav(&rt.state), Nav::OFF, "nothing to go to at the top");
    into_a_folder(&mut rt);
    check(&rt, "inside a folder");
    assert!(history::nav(&rt.state).back && history::nav(&rt.state).up);
    menu(&mut rt, Act::Back);
    check(&rt, "after Back");
    assert!(history::nav(&rt.state).forward);
    menu(&mut rt, Act::Forward);
    check(&rt, "after Forward");
}

/// No step while a dialog of the window is in front, a menu is open or Search shows over the folder: the arrows are behind
/// a scrim or drawn off then, and a key belongs to what is in front.
#[test]
fn no_step_while_something_is_in_front() {
    let (_, _, mut rt) = fixture();
    into_a_folder(&mut rt);
    let inside = place(&rt.state);

    rt.update(|s, _| assert!(s.begin_new_folder()));
    settle(&mut rt);
    assert_eq!(history::nav(&rt.state), Nav::OFF, "the New folder dialog is in front");
    menu(&mut rt, Act::Back);
    assert_eq!(place(&rt.state), inside, "nothing moved under the dialog");
    press(&mut rt, Key::Escape, Mods::default());
    assert!(history::nav(&rt.state).back, "the dialog is closed");

    press(&mut rt, Key::Command('f'), ctrl());
    assert!(crate::frames::search::is_open(&rt.state), "the premise: Search is open");
    assert_eq!(
        history::nav(&rt.state),
        Nav::OFF,
        "Search shows over the folder: its toolbar draws Back off"
    );
    menu(&mut rt, Act::Back);
    assert_eq!(rt.state.listing.folder.id, inside.0, "still in the folder");
}

/// The other sections' arrows walk the shell's route history, and so does the menu.
#[test]
fn in_another_section_the_menu_takes_the_route_history_as_the_arrow_does() {
    let (_, _, mut by_menu) = fixture();
    let (_, _, mut by_arrow) = fixture();
    for rt in [&mut by_menu, &mut by_arrow] {
        go(rt, Section::Shared);
        go(rt, Section::Trash);
    }
    let nav = history::nav(&by_menu.state);
    assert_eq!((nav.back, nav.forward), arrows(&by_menu), "Trash's arrows");
    assert!(nav.back && !nav.up);

    menu(&mut by_menu, Act::Back);
    click(&mut by_arrow, "back");
    assert_eq!(by_menu.state.shell.app.route(), by_arrow.state.shell.app.route());
    assert_eq!(by_menu.state.shell.app.route(), &Route::section(Section::Shared));
    menu(&mut by_menu, Act::Forward);
    click(&mut by_arrow, "forward");
    assert_eq!(by_menu.state.shell.app.route(), by_arrow.state.shell.app.route());
    assert_eq!(by_menu.state.shell.app.route(), &Route::section(Section::Trash));
}

/// Settings has no toolbar: Back leaves it, as Alt+Left and Esc do, and there is no Forward from it.
#[test]
fn in_settings_the_menus_back_leaves_it() {
    let (_, _, mut rt) = fixture();
    press(&mut rt, Key::Command(','), ctrl());
    assert!(matches!(rt.state.shell.app.screen(), Screen::Settings(_)));
    let nav = history::nav(&rt.state);
    assert!(nav.back && !nav.forward && !nav.up);
    menu(&mut rt, Act::Back);
    assert!(matches!(rt.state.shell.app.screen(), Screen::Drive(_)), "Files again");
}

/// A shut gate (a lock, a sign-out) takes no step: the window shows its gate's own screen.
#[test]
fn a_shut_gate_takes_no_step() {
    let (engine, _, mut rt) = fixture();
    into_a_folder(&mut rt);
    engine.set_gate(GateState::Locked);
    rt.update(|s, _| assert!(s.shell.refresh()));
    settle(&mut rt);
    assert_eq!(history::nav(&rt.state), Nav::OFF);
    let before = place(&rt.state);
    menu(&mut rt, Act::Back);
    assert_eq!(place(&rt.state), before);
}

/// An open file: the toolbar's Back closes it, there is no Forward, and the menu does what the arrow does.
#[test]
fn with_a_file_open_the_menus_back_closes_it_as_the_arrow_does() {
    let (_, _, mut by_menu) = fixture();
    let (_, _, mut by_arrow) = fixture();
    for rt in [&mut by_menu, &mut by_arrow] {
        let file = rt
            .state
            .listing
            .items
            .iter()
            .find(|i| !i.is_folder)
            .expect("a file")
            .id
            .clone();
        rt.update(|s, _| {
            dispatch(s, Event::OpenItem(file));
        });
        settle(rt);
        assert!(rt.state.shell.app.route().item.is_some(), "the premise: a file is open");
    }
    let nav = history::nav(&by_menu.state);
    assert!(
        nav.back && !nav.forward && !nav.up,
        "Back closes it and that is all: {nav:?}"
    );
    menu(&mut by_menu, Act::Back);
    click(&mut by_arrow, "back");
    assert_eq!(by_menu.state.shell.app.route(), by_arrow.state.shell.app.route());
    assert!(by_menu.state.shell.app.route().item.is_none(), "the file is closed");
}

/// Photos: Back leaves an open photo, and in the grid there is nowhere to go back to, as its toolbar says.
#[test]
fn in_photos_the_menus_back_leaves_an_open_photo_and_is_off_in_the_grid() {
    let (_, _, mut rt) = fixture();
    go(&mut rt, Section::Photos);
    assert!(rt.state.photos.viewing().is_none(), "the premise: the grid");
    assert!(!history::nav(&rt.state).back, "nowhere to go back to in the grid");
    rt.update(|s, _| s.photos.open_tile(0, 4));
    settle(&mut rt);
    assert!(rt.state.photos.viewing().is_some(), "the premise: a photo is open");
    assert_eq!(
        history::nav(&rt.state),
        Nav {
            back: true,
            forward: false,
            up: false
        }
    );
    menu(&mut rt, Act::Back);
    assert!(rt.state.photos.viewing().is_none(), "the photo is closed");
    assert!(!history::nav(&rt.state).back);
}
