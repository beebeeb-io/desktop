//! Version history (DW-0413) with a long list, and the list arriving after the dialog opened.

use crate::frames::files::actions_data::Version;
use crate::frames::files::source::*;
use crate::frames::files::tests::{centre, click, find, info, settle};
use crate::frames::files::{Sort, action_scenes};
use crate::shell::{host, redraw};
use crate::source::DriveItem;
use crate::{State, init, view};
use rune::{Env, Runtime};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const ENV: Env = Env {
    system_dark: false,
    scale: 2.0,
};
const SIZE: (f32, f32) = (1440.0, 900.0);

fn version(n: usize) -> Version {
    Version {
        id: format!("v-{n}"),
        when: format!("Version {n}"),
        size: "1 KB".to_string(),
        current: n == 0,
        changed_on: None,
    }
}

fn runtime(state: State) -> Runtime<State> {
    let mut rt = Runtime::new(state, view, SIZE, ENV);
    rt.poll = Some(host::poll);
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn inside(inner: [f32; 4], outer: [f32; 4]) -> bool {
    inner[1] >= outer[1] - 0.5 && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5
}

#[test]
fn seventy_five_versions_fit_the_window_and_the_last_row_restores_once() {
    let mut state = init();
    let item = state
        .listing
        .items
        .iter()
        .find(|i| i.id == "contract")
        .expect("the board's file")
        .clone();
    let mut fixture = FilesFixture::default();
    // A restore keeps what was there and adds the new current one: 74 become 75.
    assert!(fixture.more.restore(&item, (0..74).map(version).collect(), "v-1"));
    let calls = fixture.calls.clone();
    state.actions.source = Box::new(fixture);
    let mut rt = runtime(state);
    rt.update(|s, _| action_scenes::versions(s));
    settle(&mut rt);

    let window = [0.0, 0.0, SIZE.0, SIZE.1];
    let card = info(&rt, "dlg").rect;
    assert!(inside(card, window), "the dialog is {card:?} in a {SIZE:?} window");
    for key in ["dlg-title", "btn-74"] {
        assert!(inside(info(&rt, key).rect, card), "{key} is in view");
    }
    assert!(find(&rt, "btn-75").is_none(), "74 Restores and Done");
    assert!(
        !inside(info(&rt, "btn-73").rect, card),
        "the last row starts below the fold"
    );

    let (x, y) = centre(&rt, "dlg-body");
    rt.wheel_xy(x, y, 0.0, -100_000.0);
    settle(&mut rt);
    let body = info(&rt, "dlg-body").rect;
    let last = info(&rt, "btn-73").rect;
    assert!(
        inside(last, body),
        "the last row's Restore {last:?} is not in the body {body:?}"
    );
    assert!(inside(info(&rt, "btn-74").rect, card), "Done stays");

    click(&mut rt, "btn-73");
    let asked = calls.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "one press, one call: {asked:?}");
    assert!(matches!(&asked[0], Call::RestoreVersion(file, _) if file == "contract"));
}

/// What the source holds of the file, moved from outside as an engine's answer moves it.
type Held = Arc<Mutex<(Vec<Version>, Read)>>;

struct Late(Held);

impl FilesSource for Late {
    fn versions(&self, _: &DriveItem) -> Vec<Version> {
        self.0.lock().unwrap().0.clone()
    }
    fn versions_state(&self, _: &DriveItem) -> Read {
        self.0.lock().unwrap().1
    }
    fn counts(&self) -> Option<Counts> {
        None
    }
    fn account(&self) -> Option<Account> {
        None
    }
    fn storage_split(&self) -> Option<StorageSplit> {
        None
    }
    fn sync_state(&self) -> Option<String> {
        None
    }
    fn details(&self, item: &DriveItem, folder: &str) -> Details {
        NoEngine.details(item, folder)
    }
    fn changed_label(&self, _: &DriveItem) -> Option<String> {
        None
    }
    fn can_add(&self, _: Option<&str>) -> bool {
        false
    }
    fn sort_of(&self, _: Option<&str>) -> Option<Sort> {
        None
    }
    fn set_sort(&mut self, _: Option<&str>, _: Sort) {}
    fn trash(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        NoEngine.trash(items)
    }
    fn restore(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        NoEngine.restore(items)
    }
    fn duplicate(&mut self, items: &[DriveItem], taken: &[&str]) -> Result<(), ActionError> {
        NoEngine.duplicate(items, taken)
    }
    fn keep_offline(&mut self, items: &[DriveItem], keep: bool) -> Result<(), ActionError> {
        NoEngine.keep_offline(items, keep)
    }
    fn copy_link(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        NoEngine.copy_link(items)
    }
    fn open(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        NoEngine.open(items)
    }
    fn show_in_file_explorer(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        NoEngine.show_in_file_explorer(items)
    }
    fn upload(&mut self, folder: Option<&str>, files: &[PathBuf]) -> Result<(), ActionError> {
        NoEngine.upload(folder, files)
    }
    fn new_folder(&mut self, parent: Option<&str>, name: &str) -> Result<(), ActionError> {
        NoEngine.new_folder(parent, name)
    }
    fn rename(&mut self, item: &DriveItem, name: &str) -> Result<(), ActionError> {
        NoEngine.rename(item, name)
    }
    fn move_to(&mut self, items: &[DriveItem], folder: Option<&str>) -> Result<(), ActionError> {
        NoEngine.move_to(items, folder)
    }
    fn free_up_space(&mut self, items: &[DriveItem]) -> Result<(), ActionError> {
        NoEngine.free_up_space(items)
    }
    fn open_in_file_explorer(&mut self, folder: Option<&str>) -> Result<(), ActionError> {
        NoEngine.open_in_file_explorer(folder)
    }
    fn changes(&mut self) -> Vec<Change> {
        Vec::new()
    }
}

/// The engine's ring after its answer: whether the window asks to be drawn, and if so, draw it.
fn rang(rt: &mut Runtime<State>) -> bool {
    let draw = rt.update_if(redraw::engine_woke);
    settle(rt);
    draw
}

fn line(rt: &Runtime<State>) -> String {
    info(rt, "dlg-text-0").text.unwrap_or_default()
}

#[test]
fn the_list_a_failure_and_the_list_after_a_restore_draw_by_themselves() {
    let held: Held = Arc::new(Mutex::new((Vec::new(), Read::Loading)));
    let mut state = init();
    state.actions.source = Box::new(Late(held.clone()));
    let mut rt = runtime(state);
    rt.update(|s, _| action_scenes::versions(s));
    settle(&mut rt);
    assert_eq!(line(&rt), "Loading the versions\u{2026}");
    rang(&mut rt);
    assert!(!rang(&mut rt), "nothing new, no redraw");

    *held.lock().unwrap() = ((0..3).map(version).collect(), Read::Answered);
    assert!(rang(&mut rt), "the list arrived");
    assert!(find(&rt, "item-0-2").is_some());

    held.lock().unwrap().0.insert(0, version(9));
    assert!(rang(&mut rt), "the list after a Restore");
    assert!(find(&rt, "item-0-3").is_some());

    *held.lock().unwrap() = (Vec::new(), Read::Failed(ActionError::Offline));
    assert!(rang(&mut rt), "a failure");
    assert_eq!(line(&rt), "Version history needs a connection.");

    // Closed and opened again with no ring between: the same failure answers the new ask, and
    // is not taken for what is already drawn.
    rt.state.actions.dialog = None;
    rt.update(|_, _| {});
    settle(&mut rt);
    *held.lock().unwrap() = (Vec::new(), Read::Loading);
    rt.update(|s, _| action_scenes::versions(s));
    rt.update(|_, _| {});
    settle(&mut rt);
    assert_eq!(line(&rt), "Loading the versions\u{2026}");
    *held.lock().unwrap() = (Vec::new(), Read::Failed(ActionError::Offline));
    assert!(rang(&mut rt), "the same failure again");
    assert_eq!(line(&rt), "Version history needs a connection.");
}
