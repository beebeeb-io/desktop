//! The menu table of `docs/macos/menu-bar-and-windows.md` §1, read as data (tests ported from §9.2).

use std::collections::HashSet;

use super::*;

fn rows() -> impl Iterator<Item = &'static Row> {
    TABLE.iter().filter(|r| !r.id.is_empty())
}

fn entries(menu: &str) -> Vec<&'static str> {
    TABLE
        .iter()
        .take_while(|r| r.menu == menu || r.id.is_empty())
        .map(|r| r.label)
        .collect()
}

#[test]
fn the_macos_items_have_the_words_keys_and_targets_of_f1_to_f11() {
    let expect: &[(&str, &str, &str, Act)] = &[
        ("about", "About Beebeeb", "", Act::Native),
        ("settings", "Settings…", "cmd+,", Act::Settings),
        (
            "check-for-updates",
            "Check for Updates…",
            "shift+cmd+u",
            Act::CheckForUpdates,
        ),
        ("pause-resume", "Pause Sync", "shift+cmd+p", Act::PauseResume),
        ("sign-out", "Sign Out…", "shift+cmd+l", Act::SignOut),
        ("hide", "Hide Beebeeb", "cmd+h", Act::Native),
        ("quit", "Quit Beebeeb", "cmd+q", Act::Native),
        ("open-in-finder", "Open in Finder", "cmd+o", Act::OpenInFinder),
        ("open-web-app", "Open Web App", "shift+cmd+o", Act::OpenWebApp),
        ("home", "Home", "cmd+1", Act::Home),
        ("back", "Back", "cmd+[", Act::Back),
        ("forward", "Forward", "cmd+]", Act::Forward),
        ("enclosing-folder", "Enclosing Folder", "cmd+up", Act::EnclosingFolder),
        ("shortcuts", "Keyboard shortcuts", "cmd+/", Act::Shortcuts),
    ];
    for (id, label, key, act) in expect {
        let row = row(id).unwrap_or_else(|| panic!("{id} is in the table"));
        assert_eq!((row.label, row.key, row.act), (*label, *key, *act), "{id}");
    }
}

#[test]
fn each_key_is_bound_once_and_the_legacy_items_are_gone() {
    let mut seen = HashSet::new();
    for row in rows().filter(|r| !r.key.is_empty()) {
        let key: Shortcut = row.key.parse().unwrap_or_else(|_| panic!("{} parses", row.key));
        assert!(seen.insert(key), "{} is bound twice", row.key);
    }
    // F10 and F11 (the legacy File › Settings and the duplicates) are not in the table.
    assert_eq!(rows().filter(|r| r.act == Act::Settings).count(), 1);
    assert!(rows().all(|r| !r.key.to_lowercase().contains("f10") && !r.key.to_lowercase().contains("f11")));
    let ids: HashSet<_> = rows().map(|r| r.id).collect();
    assert_eq!(ids.len(), rows().count(), "ids are unique");
}

#[test]
fn the_menu_is_the_order_of_section_1() {
    let app: Vec<_> = entries(APP);
    assert_eq!(
        app,
        [
            "About Beebeeb",
            "Settings…",
            "Check for Updates…",
            "Pause Sync",
            "",
            "Sign Out…",
            "",
            "Hide Beebeeb",
            "Hide Others",
            "Show All",
            "",
            "Quit Beebeeb"
        ]
    );
    let file: Vec<_> = rows().filter(|r| r.menu == "File").map(|r| r.label).collect();
    assert_eq!(file, ["Open in Finder", "Open Web App"]);
    let view: Vec<_> = rows().filter(|r| r.menu == "View").map(|r| r.label).collect();
    assert_eq!(view, ["Home", "Back", "Forward", "Enclosing Folder"]);
    let help: Vec<_> = rows().filter(|r| r.menu == "Help").map(|r| r.label).collect();
    assert_eq!(help, ["Keyboard shortcuts", "Report a problem"]);
    // Menus come in the order App, File, View, Help (Edit and Window are rune's).
    let mut menus: Vec<&str> = Vec::new();
    for r in rows() {
        if menus.last() != Some(&r.menu) {
            menus.push(r.menu);
        }
    }
    assert_eq!(menus, [APP, "File", "View", "Help"]);
}

#[test]
fn the_pause_label_follows_the_pause_state() {
    assert_eq!(pause_label(false), "Pause Sync");
    assert_eq!(pause_label(true), "Resume Sync");
    assert_eq!(row("pause-resume").map(|r| r.label), Some(PAUSE_LABEL));
}

#[test]
fn every_item_is_installed_once() {
    let installed = items(Shown::default());
    let own = rows().filter(|r| r.act != Act::Native).count();
    let lines = TABLE.iter().filter(|r| r.id.is_empty()).count();
    assert_eq!(installed.len(), own + lines);
}

/// A greyed item that does nothing is worse than none (MNU-09, 10, 14-17, 21): the menu holds only items that act.
/// Upload Files… and New Folder… come back when the work that builds them lands.
#[test]
fn no_item_is_a_stub_that_does_nothing() {
    for id in [
        "upload-files",
        "new-folder",
        "zoom-in",
        "zoom-out",
        "actual-size",
        "documentation",
        "service-status",
    ] {
        assert!(row(id).is_none(), "{id} is a stub: it is not in the menu");
    }
}

/// Fix-all 2, item 10: View › Back, Forward and Enclosing Folder carry Finder's own keys, set as Finder sets them: a
/// character and ⌘ (`[`, `]`, and the up arrow), not the key where a US keyboard has the character. AppKit matches a
/// menu item by what the key types, so these match on every layout as Finder's items do; on a layout that types `[` with
/// Option, Finder's ⌘[ is that key too.
#[test]
fn back_forward_and_the_enclosing_folder_have_finders_keys() {
    use rune::PhysicalKeyCode;
    for (id, key, caps) in [
        ("back", PhysicalKeyCode::BracketLeft, "["),
        ("forward", PhysicalKeyCode::BracketRight, "]"),
        ("enclosing-folder", PhysicalKeyCode::ArrowUp, "\u{2191}"),
    ] {
        let row = row(id).unwrap_or_else(|| panic!("{id} is in the table"));
        let shortcut: Shortcut = row.key.parse().unwrap_or_else(|_| panic!("{} parses", row.key));
        assert_eq!(shortcut.physical_key(), key, "{id}");
        // ⌘ is the key Rune calls `logo` on every system. Its `cmd` names that key on a Mac only (elsewhere `cmd` is
        // Ctrl), and the tests of this table run on Linux and Windows too.
        let mods = shortcut.modifiers();
        assert!(
            mods.logo && !mods.shift && !mods.alt && !mods.ctrl,
            "{id} is ⌘ and nothing else"
        );
        assert_eq!(shortcut.menu_keycaps().last().map(String::as_str), Some(caps), "{id}");
    }
}

/// The three items follow the window in front (`history::nav`), each its own step; every other item is always on. An
/// item that is off takes no key (AppKit skips a disabled item), so ⌘↑ is the text field's own where nothing is above,
/// and ⌘[ never leaves a dialog.
#[test]
fn the_steps_follow_the_window_in_front_and_every_other_item_stays_on() {
    let none = Nav::OFF;
    for act in [
        Act::Settings,
        Act::PauseResume,
        Act::SignOut,
        Act::OpenInFinder,
        Act::Home,
        Act::Shortcuts,
    ] {
        assert!(is_on(act, none), "{act:?} does not depend on the window's history");
    }
    assert!(!is_on(Act::Back, none) && !is_on(Act::Forward, none) && !is_on(Act::EnclosingFolder, none));
    let only = |back, forward, up| Nav { back, forward, up };
    assert!(is_on(Act::Back, only(true, false, false)));
    assert!(!is_on(Act::Forward, only(true, false, false)) && !is_on(Act::EnclosingFolder, only(true, false, false)));
    assert!(is_on(Act::Forward, only(false, true, false)) && !is_on(Act::Back, only(false, true, false)));
    assert!(is_on(Act::EnclosingFolder, only(false, false, true)) && !is_on(Act::Back, only(false, false, true)));
    // The pause state and the steps are one state, and every combination builds the same items.
    for paused in [false, true] {
        for nav in [none, only(true, true, true)] {
            assert_eq!(items(Shown { paused, nav }).len(), items(Shown::default()).len());
        }
    }
}
