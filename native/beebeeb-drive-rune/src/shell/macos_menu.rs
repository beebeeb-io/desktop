//! The macOS menu bar (`docs/macos/menu-bar-and-windows.md` §1, F1-F15): ONE table of the app's own items, each with
//! its words, its key and the shell action the Windows tray or Settings already has. Rune's `native_menu` draws it
//! (`menu_item`, key equivalents); `App::standard_menus` draws Edit and Window; AppKit's default app menu keeps
//! About, Hide, Hide Others, Show All and Quit (⌘Q: `macos_quit` asks about unsaved changes first, then `host::on_quit`). An item whose action is not built
//! on macOS yet is not in the table at all: a dead item is worse than none (Upload Files…, New Folder…, Zoom,
//! Documentation and Service status come back with the work that builds them).
//!
//! View › Back, Forward and Enclosing Folder (⌘[, ⌘], ⌘↑: Finder's own keys, set as Finder sets them, a character and ⌘,
//! so AppKit matches them on every keyboard layout as it matches Finder's) take the step of the window's own toolbar
//! arrow (`shell::history`), and are on or off as that arrow is; the window's poll tells the menu (`set_nav`).

use rune::{MenuItem, Shortcut, Tx};

use super::app::{Event, Route, Section, SettingsPane};
use super::history::{self, Nav, Step};
use crate::State;

/// What an item does. `Native`: AppKit draws and runs it (About, Hide…, Quit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Native,
    Settings,
    CheckForUpdates,
    PauseResume,
    SignOut,
    OpenInFinder,
    OpenWebApp,
    Home,
    Back,
    Forward,
    EnclosingFolder,
    Shortcuts,
    ReportProblem,
}

/// One row of the table.
#[derive(Clone, Copy, Debug)]
pub struct Row {
    pub menu: &'static str,
    pub id: &'static str,
    pub label: &'static str,
    /// An accelerator in rune's notation ("cmd+shift+u"); "" for none. Shown by AppKit.
    pub key: &'static str,
    pub act: Act,
}

const fn r(menu: &'static str, id: &'static str, label: &'static str, key: &'static str, act: Act) -> Row {
    Row {
        menu,
        id,
        label,
        key,
        act,
    }
}

/// A line between two groups of one menu.
pub const SEP: Row = r("", "", "", "", Act::Native);

/// The label the pause item has while syncing, and while paused.
pub const PAUSE_LABEL: &str = "Pause Sync";
pub const RESUME_LABEL: &str = "Resume Sync";

/// §1, top to bottom, menu by menu. The app menu's name is the product's (`identity.product_name()`), written
/// "Beebeeb" here for the table and filled in by [`items`].
pub const APP: &str = "Beebeeb";

pub const TABLE: &[Row] = &[
    r(APP, "about", "About Beebeeb", "", Act::Native),
    r(APP, "settings", "Settings…", "cmd+,", Act::Settings),
    r(
        APP,
        "check-for-updates",
        "Check for Updates…",
        "shift+cmd+u",
        Act::CheckForUpdates,
    ),
    r(APP, "pause-resume", PAUSE_LABEL, "shift+cmd+p", Act::PauseResume),
    SEP,
    r(APP, "sign-out", "Sign Out…", "shift+cmd+l", Act::SignOut),
    SEP,
    r(APP, "hide", "Hide Beebeeb", "cmd+h", Act::Native),
    r(APP, "hide-others", "Hide Others", "alt+cmd+h", Act::Native),
    r(APP, "show-all", "Show All", "", Act::Native),
    SEP,
    r(APP, "quit", "Quit Beebeeb", "cmd+q", Act::Native),
    r("File", "open-in-finder", "Open in Finder", "cmd+o", Act::OpenInFinder),
    SEP,
    r("File", "open-web-app", "Open Web App", "shift+cmd+o", Act::OpenWebApp),
    r("View", "home", "Home", "cmd+1", Act::Home),
    SEP,
    r("View", "back", "Back", "cmd+[", Act::Back),
    r("View", "forward", "Forward", "cmd+]", Act::Forward),
    r(
        "View",
        "enclosing-folder",
        "Enclosing Folder",
        "cmd+up",
        Act::EnclosingFolder,
    ),
    r("Help", "shortcuts", "Keyboard shortcuts", "cmd+/", Act::Shortcuts),
    r("Help", "report-a-problem", "Report a problem", "", Act::ReportProblem),
];

/// The pause item's words for the engine's state: what it WILL do (F3).
pub fn pause_label(paused: bool) -> &'static str {
    if paused {
        RESUME_LABEL
    } else {
        PAUSE_LABEL
    }
}

/// The entry of the table the item `id` is (a separator has none).
#[allow(dead_code)] // no caller yet in every build; kept with its tests
pub fn row(id: &str) -> Option<&'static Row> {
    TABLE.iter().find(|row| !row.id.is_empty() && row.id == id)
}

/// Runs one action on the main window's turn. The same calls as the tray's menu and Settings (`host::on_menu`).
pub fn run(act: Act, s: &mut State, tx: &mut Tx) {
    use super::app::Intent;
    use super::host::{dispatch, request};
    match act {
        Act::Native => {}
        Act::Settings | Act::CheckForUpdates => {
            // Settings has no About pane of its own yet: both open its first page (the update line is on General).
            request(s, Intent::Settings(SettingsPane::General));
        }
        Act::PauseResume => {
            let result = if s.shell.actions.tray_inputs().paused {
                s.shell.actions.resume_sync()
            } else {
                s.shell.actions.pause_sync()
            };
            if let Err(error) = result {
                super::host::log(format!("the menu bar: pause or resume did not run ({error:?})"));
            }
            s.shell.refresh();
        }
        Act::SignOut => {
            s.shell.open_main();
            // The Security page with its "Sign out of this app" confirmation up (DW-A57).
            crate::frames::account::go(s, "DW-A57");
        }
        Act::OpenInFinder => {
            if let Err(error) = s.shell.actions.open_in_file_explorer() {
                super::host::log(format!("the menu bar: open in Finder did not run ({error:?})"));
            }
        }
        Act::OpenWebApp => super::intents::open_for_signin(WEB_APP),
        Act::Home => {
            let _ = dispatch(s, Event::Navigate(Route::section(Section::Files)));
            s.shell.open_main();
        }
        // Only act on an open window; they never open one (rule 2). The step of the window's own arrow.
        Act::Back => key_step(s, tx, Step::Back),
        Act::Forward => key_step(s, tx, Step::Forward),
        Act::EnclosingFolder => key_step(s, tx, Step::Up),
        Act::Shortcuts => {
            let _ = dispatch(s, Event::OpenDialog(super::app::Dialog::Shortcuts));
            s.shell.open_main();
        }
        // The dialog of Settings (fa2-support): it saves the bundle, and shows the address of support and the buttons
        // that copy it, for a Mac with no email account. Signed out or locked there is no Settings to show and the
        // window may show no dialog: the system's own question says the address and copies it (`support_ask`).
        Act::ReportProblem => {
            if s.shell.app.gate() == super::app::GateState::Ready {
                s.shell.open_main();
                crate::frames::settings::go(s, "DW-0782");
            } else {
                super::support_ask::open(s, tx);
            }
        }
    }
}

/// ⌘[, ⌘] and ⌘↑: the step the toolbar's arrow of the window in front takes, and one line of what it did (the step, how
/// deep the window's history was, whether the window moved: `history::log_key_step`).
fn key_step(s: &mut State, tx: &mut Tx, step: Step) {
    let depth = history::depth(s, step);
    let moved = history::go(s, tx, step);
    history::log_key_step(step, depth, moved);
}

/// The web app (`repos/web`).
pub const WEB_APP: &str = "https://app.beebeeb.io";

// A menu action is a plain `fn` pointer, so each action has its own function.
macro_rules! actions {
    ($($act:ident),* $(,)?) => {
        fn action_for(act: Act) -> fn(&mut State, &mut Tx) {
            match act {
                $(Act::$act => |s, tx| run(Act::$act, s, tx),)*
                Act::Native => |_, _| {},
            }
        }
    };
}
actions!(
    Settings,
    CheckForUpdates,
    PauseResume,
    SignOut,
    OpenInFinder,
    OpenWebApp,
    Home,
    Back,
    Forward,
    EnclosingFolder,
    Shortcuts,
    ReportProblem,
);
/// What the menu bar shows of the app's own items besides their fixed words: the pause item's words, and which of View ›
/// Back, Forward and Enclosing Folder can be taken now. Two writers change it (the pause thread, the window's poll):
/// each sets the menu from the whole of it, never from its own half over the other's old one ([`SHOWN`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub paused: bool,
    pub nav: Nav,
}

/// Whether an item can be used now: View › Back, Forward and Enclosing Folder follow the window in front (`history::nav`),
/// every other item is always on.
pub fn is_on(act: Act, nav: Nav) -> bool {
    match act {
        Act::Back => nav.back,
        Act::Forward => nav.forward,
        Act::EnclosingFolder => nav.up,
        _ => true,
    }
}

/// The app's own native items, in §1's order, as `shown` says. The AppKit-drawn rows (About, Hide…, Quit) are not here.
/// Items are placed after About in the app menu, in this order; the others in their named menu. Back, Forward and
/// Enclosing Folder are off while the window's own arrow is (a disabled item takes no key either).
pub fn items(shown: Shown) -> Vec<MenuItem<State>> {
    let mut out = Vec::new();
    // A line goes in the menu of the row before it.
    let mut menu = APP;
    for row in TABLE {
        if row.id.is_empty() {
            let line = MenuItem::separator();
            out.push(if menu == APP { line } else { line.menu(menu) });
            continue;
        }
        menu = row.menu;
        if row.act == Act::Native {
            continue;
        }
        let label = if row.act == Act::PauseResume {
            pause_label(shown.paused)
        } else {
            row.label
        };
        let mut item = MenuItem::<State>::new(label, action_for(row.act))
            .id(row.id)
            .enabled(is_on(row.act, shown.nav));
        if row.menu != APP {
            item = item.menu(row.menu);
        }
        if let Ok(key) = row.key.parse::<Shortcut>() {
            item = item.key_equivalent(key);
        }
        out.push(item);
    }
    out
}

/// What the bar shows now (one bar per process). A writer holds the lock across its `set_menu`, so the two never cross.
#[cfg(target_os = "macos")]
static SHOWN: std::sync::Mutex<Shown> = std::sync::Mutex::new(Shown {
    paused: false,
    nav: Nav::OFF,
});

/// The app's name for the system's own menu items (About, Hide, Quit): those take the process's name, which is the
/// binary's until it is set. Before the first menu is made.
#[cfg(target_os = "macos")]
pub fn name_process(name: &str) {
    objc2_foundation::NSProcessInfo::processInfo().setProcessName(&objc2_foundation::NSString::from_str(name));
}

/// Installs the menu on the main app (macOS only): Edit and Window from rune, the rest from [`items`]. The steps start
/// off: the window's first poll turns on what its arrows can do.
#[cfg(target_os = "macos")]
pub fn install(app: rune::App<State>, paused: bool) -> rune::App<State> {
    let shown = Shown { paused, nav: Nav::OFF };
    *SHOWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = shown;
    items(shown)
        .into_iter()
        .fold(app.standard_menus(), |app, item| app.menu_item(item))
}

/// Sets the menu again with `change` made to what it shows, when that changes anything (`set_menu` rebuilds the items).
#[cfg(target_os = "macos")]
fn show(main: &rune::AppHandle<State>, change: impl FnOnce(&mut Shown)) {
    let mut shown = SHOWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut next = *shown;
    change(&mut next);
    if next != *shown && main.set_menu(items(next)).is_ok() {
        *shown = next;
    }
}

/// Keeps the pause item's words true to the engine: a thread reads the pause state each second and, when it
/// changed (the status bar, the tray, Settings or a persisted pause all reach it), sets the menu again.
#[cfg(target_os = "macos")]
pub fn follow_pause(main: rune::AppHandle<State>, actions: std::sync::Arc<dyn super::actions::ShellActions>) {
    let _ = std::thread::Builder::new().name("menu-pause".into()).spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let paused = actions.tray_inputs().paused;
            show(&main, |shown| shown.paused = paused);
        }
    });
}

/// Keeps View › Back, Forward and Enclosing Folder on or off as the window in front says (`history::nav`: what its toolbar's
/// arrows can do). Called by the window's poll on its thread; it sets the menu only when the answer changed.
#[cfg(target_os = "macos")]
pub fn set_nav(main: &rune::AppHandle<State>, nav: Nav) {
    show(main, |shown| shown.nav = nav);
}

#[cfg(test)]
#[path = "macos_menu_tests.rs"]
mod tests;
