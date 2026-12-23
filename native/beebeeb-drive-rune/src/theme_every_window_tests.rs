//! The Theme setting decides the palette of every window, against the system's mode, and no view asks the system
//! on its own.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rune::{Color, Env, Runtime};

use crate::frames::settings::source::ThemeChoice;
use crate::frames::tray::Ui as TrayUi;
use crate::shell::app::GateState;
use crate::shell::host::Shell;
use crate::shell::platform::fake::FakePlatform;
use crate::shell::{registry, state};
use crate::theme::{self, tokens};
use crate::{State, init};

fn fill_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Color {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("no element keyed {key}"))
        .fill
}

fn drawn(state: State, view: fn(&State, &mut rune::Cx<State>) -> rune::El, system_dark: bool) -> Runtime<State> {
    let env = Env {
        system_dark,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (1278.0, 798.0), env);
    rt.frame(0.0);
    rt
}

/// The Files window, its sidebar, the lock screen and the popover, under one choice and the opposite system mode.
fn four_windows_follow(choice: ThemeChoice, system_dark: bool, dark: bool) {
    theme::set_choice(choice);
    let t = tokens::theme(dark);

    let files = drawn(init(), crate::view, system_dark);
    assert_eq!(fill_of(&files, "window"), t.bg, "Files window");
    assert_eq!(fill_of(&files, "sidebar"), t.sidebar_bg, "sidebar");

    let engine = std::sync::Arc::new(crate::shell::actions::FixtureEngine::ready());
    engine.set_gate(GateState::Locked);
    let locked = state::init_with(Shell::fixture_on(engine, std::sync::Arc::new(FakePlatform::default())));
    let locked = drawn(locked, registry::view, system_dark);
    assert_eq!(fill_of(&locked, "window"), t.bg, "lock screen");

    let mut popover = init();
    popover.tray = Some(TrayUi::board("DW-1221").expect("the flyout frame"));
    let env = Env {
        system_dark,
        scale: 2.0,
    };
    let mut popover = Runtime::new(popover, crate::view, (360.0, 560.0), env);
    popover.frame(0.0);
    assert_eq!(fill_of(&popover, "fly"), t.card, "popover");
}

#[test]
fn dark_is_chosen_on_a_light_system() {
    four_windows_follow(ThemeChoice::Dark, false, true);
}

#[test]
fn light_is_chosen_on_a_dark_system() {
    four_windows_follow(ThemeChoice::Light, true, false);
}

#[test]
fn system_follows_the_system() {
    four_windows_follow(ThemeChoice::System, true, true);
    four_windows_follow(ThemeChoice::System, false, false);
}

#[test]
fn a_change_of_the_choice_asks_for_a_redraw_once() {
    let asked = Rc::new(Cell::new(0));
    let counting = asked.clone();
    theme::on_change(move || counting.set(counting.get() + 1));
    theme::set_choice(ThemeChoice::Dark);
    theme::set_choice(ThemeChoice::Dark);
    assert_eq!(asked.get(), 1);
    theme::set_choice(ThemeChoice::System);
    assert_eq!(asked.get(), 2);
}

fn sources(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("a source folder") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            sources(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}

/// A view that reads the system's mode itself ignores the Theme setting.
#[test]
fn no_view_outside_the_helper_reads_the_system_mode() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    assert!(files.len() > 100, "the sources were not found");
    let mut reads = Vec::new();
    for path in files {
        let name = path
            .strip_prefix(&src)
            .expect("under src")
            .to_string_lossy()
            .replace('\\', "/");
        let file = name.rsplit('/').next().unwrap_or_default();
        if name == "theme/choice.rs" || file.contains("tests") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("a source file");
        for (i, line) in text.lines().enumerate() {
            if line.contains("system_dark()") || line.contains(".system_dark") {
                reads.push(format!("{name}:{}", i + 1));
            }
        }
    }
    assert!(reads.is_empty(), "use theme::dark(cx): {reads:?}");
}
