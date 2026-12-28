//! dm-149: a folder opens on the press (the route, then skeleton rows), the worker wakes the window when its answer
//! is in, a folder read earlier shows its last rows at once, and Backups rows are drawn once (never plain, then
//! protected).

use super::reread::{FolderReads, ReadFor};
use super::source::{Account, Counts, Details, FilesSource, NoEngine, StorageSplit};
use super::tests::{find, runtime_of, settle};
use super::*;
use crate::source::{Crumb, DriveItem, Listing};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use rune::Runtime;

type R = Result<(), ActionError>;

fn crumb(id: &str, name: &str) -> Crumb {
    Crumb {
        id: Some(id.into()),
        name: name.into(),
    }
}

fn file(id: &str, parent: &str) -> DriveItem {
    DriveItem {
        id: id.into(),
        parent_id: Some(parent.into()),
        name: format!("{id}.txt"),
        is_folder: false,
        size: Some(10),
        child_count: None,
        modified_at: crate::ui::file_list::board_stamp("Today, 09:12"),
        mime: None,
        has_thumbnail: false,
        shared_type: None,
        shared_badges: Vec::new(),
        pc_status: Some("online_only".into()),
        is_protected: false,
    }
}

/// A read that waits for the test to let it go, then answers `folder` with one file.
fn blocked_reader() -> (mpsc::Sender<()>, super::reread::FolderReader) {
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let reader: super::reread::FolderReader = Arc::new(move |folder: Option<&str>| {
        let _ = wait.lock().unwrap().recv();
        let id = folder.unwrap_or("root").to_string();
        let here = crumb(&id, "Opened folder");
        (
            Listing {
                folder: here.clone(),
                path: vec![
                    Crumb {
                        id: None,
                        name: "Files".into(),
                    },
                    here,
                ],
                items: vec![file("a-file", &id)],
            },
            None,
        )
    });
    (go, reader)
}

fn first_folder_row(s: &State) -> usize {
    s.listing
        .items
        .iter()
        .position(|i| i.is_folder && !i.is_protected)
        .expect("a folder row")
}

#[test]
fn the_press_shows_the_new_route_and_skeleton_rows_while_the_read_is_out() {
    let mut state = crate::init();
    let (_go, reader) = blocked_reader();
    state.folder_reads.reader = Some(reader);
    let row = first_folder_row(&state);
    let (id, name) = (
        state.listing.items[row].id.clone(),
        state.listing.items[row].name.clone(),
    );
    let mut rt = runtime_of(state);
    rt.update(|s, tx| {
        s.open_row(row, tx);
    });
    settle(&mut rt);
    let s = &rt.state;
    assert!(s.folder_reads.pending.is_some(), "the read is still out");
    assert_eq!(
        s.listing.folder.id.as_deref(),
        Some(id.as_str()),
        "the route is the new folder's"
    );
    assert_eq!(s.listing.folder.name, name, "its title");
    assert_eq!(s.listing.path.last().map(|c| c.name.clone()), Some(name), "its path");
    assert!(
        s.listing.items.is_empty() && s.selected.is_none(),
        "the old rows and selection are gone"
    );
    assert!(s.listing.path.len() >= 2 || s.listing.folder.id.is_some());
    assert!(find(&rt, "skel-0").is_some(), "skeleton rows stand where the rows will");
    assert!(find(&rt, "row-0").is_none(), "no row of the folder left");
    assert_eq!(rt.state.files.back.len(), 1, "Back has the folder left");
}

#[test]
fn a_finished_read_wakes_the_window_with_no_other_event() {
    let woken = Arc::new(AtomicUsize::new(0));
    let mut reads = FolderReads::default();
    let (go, reader) = blocked_reader();
    reads.reader = Some(reader);
    let w = woken.clone();
    reads.waker = Some(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    assert!(reads.ask(Some("f-1".into()), None, ReadFor::Open));
    assert_eq!(woken.load(Ordering::SeqCst), 0, "nothing woke while the read blocks");
    go.send(()).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while woken.load(Ordering::SeqCst) == 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(woken.load(Ordering::SeqCst), 1, "the worker woke the window once");
    assert!(reads.take().is_some(), "and its answer was already in when it did");
}

#[test]
fn a_folder_read_before_shows_its_rows_at_once_and_the_read_merges() {
    let mut state = crate::init();
    let (go, reader) = blocked_reader();
    state.folder_reads.reader = Some(reader);
    let id = "f-seen".to_string();
    let here = crumb(&id, "Seen");
    let account = state.shell.app.account().map(str::to_owned);
    state.folder_reads.cache.put(
        account.as_deref(),
        Listing {
            folder: here.clone(),
            path: vec![
                Crumb {
                    id: None,
                    name: "Files".into(),
                },
                here,
            ],
            items: vec![file("old-file", &id)],
        },
    );
    state.open_folder(Some(id));
    assert_eq!(state.listing.items[0].id, "old-file", "its last rows show at once");
    assert!(!state.skeleton(), "no skeleton for a folder with rows");
    go.send(()).unwrap();
    let taken = loop {
        if let Some(t) = state.folder_reads.take() {
            break t;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    state.take_opened(taken.1, taken.2);
    let ids: Vec<&str> = state.listing.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["a-file"], "the read's rows now stand (old-file left)");
    assert!(state.folder_reads.opening.is_none());
}

#[test]
fn the_cache_keeps_32_folders_and_drops_with_the_session() {
    let mut reads = FolderReads::default();
    for n in 0..40 {
        let c = crumb(&format!("f-{n}"), "x");
        reads.cache.put(
            None,
            Listing {
                folder: c.clone(),
                path: vec![c],
                items: Vec::new(),
            },
        );
    }
    assert_eq!(reads.cache.len(), 32);
    assert!(reads.cache.get(None, Some("f-0")).is_none() && reads.cache.get(None, Some("f-39")).is_some());
    assert!(
        reads.cache.get(Some("other"), Some("f-39")).is_none(),
        "another account sees none"
    );
    reads.drop_pending();
    assert_eq!(reads.cache.len(), 0);
}

/// A source of the Backups tree whose places arrive when the test says so.
struct Places(Arc<AtomicBool>);

#[rustfmt::skip]
impl FilesSource for Places {
    fn counts(&self) -> Option<Counts> { None }
    fn account(&self) -> Option<Account> { None }
    fn storage_split(&self) -> Option<StorageSplit> { None }
    fn sync_state(&self) -> Option<String> { None }
    fn details(&self, item: &DriveItem, folder: &str) -> Details { NoEngine.details(item, folder) }
    fn changed_label(&self, _: &DriveItem) -> Option<String> { None }
    fn can_add(&self, _: Option<&str>) -> bool { true }
    fn sort_of(&self, _: Option<&str>) -> Option<super::Sort> { None }
    fn set_sort(&mut self, _: Option<&str>, _: super::Sort) {}
    fn trash(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn restore(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn duplicate(&mut self, _: &[DriveItem], _: &[&str]) -> R { Ok(()) }
    fn keep_offline(&mut self, _: &[DriveItem], _: bool) -> R { Ok(()) }
    fn copy_link(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn open(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn show_in_file_explorer(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn upload(&mut self, _: Option<&str>, _: &[PathBuf]) -> R { Ok(()) }
    fn new_folder(&mut self, _: Option<&str>, _: &str) -> R { Ok(()) }
    fn rename(&mut self, _: &DriveItem, _: &str) -> R { Ok(()) }
    fn move_to(&mut self, _: &[DriveItem], _: Option<&str>) -> R { Ok(()) }
    fn free_up_space(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn open_in_file_explorer(&mut self, _: Option<&str>) -> R { Ok(()) }
    fn changes(&mut self) -> Vec<super::source::Change> { Vec::new() }
    fn backups_root(&self) -> Option<String> { Some("f-b".into()) }
    fn protection(&self, _: Option<&str>, _: Option<&DriveItem>) -> Option<super::protected::Protection> {
        self.0.load(Ordering::SeqCst).then_some(super::protected::Protection::BackupsRoot)
    }
}

#[test]
fn backups_rows_wait_as_skeleton_until_the_places_arrive_never_plain_first() {
    let arrived = Arc::new(AtomicBool::new(false));
    let mut state = crate::init();
    state.actions.source = Box::new(Places(arrived.clone()));
    let root = crumb("f-b", "Backups");
    state.listing = Listing {
        folder: root.clone(),
        path: vec![
            Crumb {
                id: None,
                name: "Files".into(),
            },
            root,
        ],
        items: vec![file("dev-1", "f-b")],
    };
    state.show_detail_pane = false;
    state.tell_folder_shown();
    let mut rt = runtime_of(state);
    settle(&mut rt);
    assert!(find(&rt, "skel-0").is_some(), "skeleton while the places are out");
    assert!(find(&rt, "row-0").is_none(), "no plain row is drawn first");
    arrived.store(true, Ordering::SeqCst);
    rt.update(|_, _| {});
    settle(&mut rt);
    assert!(find(&rt, "skel-0").is_none());
    assert!(
        find(&rt, "row-0").is_some(),
        "the rows are drawn once, with their facts"
    );
}

/// dm-163: while the read is out nothing says the folder is empty; the empty answer says it.
#[test]
fn an_opening_folder_never_says_it_is_empty_until_the_read_answered_with_no_rows() {
    let said = |rt: &rune::Runtime<State>| {
        let text = |k: &str| find(rt, k).and_then(|e| e.text).unwrap_or_default();
        (text("item-count"), text("status-details"))
    };
    let mut state = crate::init();
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    state.folder_reads.reader = Some(Arc::new(move |folder: Option<&str>| {
        let _ = wait.lock().unwrap().recv();
        let here = crumb(folder.unwrap_or("root"), "Empty one");
        let path = vec![
            Crumb {
                id: None,
                name: "Files".into(),
            },
            here.clone(),
        ];
        (
            Listing {
                folder: here,
                path,
                items: Vec::new(),
            },
            None,
        )
    }));
    let row = first_folder_row(&state);
    let mut rt = runtime_of(state);
    rt.update(|s, tx| {
        s.open_row(row, tx);
    });
    settle(&mut rt);
    assert!(rt.state.folder_reads.opening.is_some(), "the read is out");
    let (count, status) = said(&rt);
    for words in [&count, &status] {
        assert!(
            !words.contains("No items") && !words.contains("Nothing in this folder yet"),
            "no word of emptiness while opening: {words:?}"
        );
    }
    go.send(()).unwrap();
    let taken = loop {
        if let Some(t) = rt.state.folder_reads.take() {
            break t;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    rt.update(|s, _| {
        s.take_opened(taken.1, taken.2);
    });
    settle(&mut rt);
    let (count, status) = said(&rt);
    assert_eq!(
        (count.as_str(), status.as_str()),
        ("No items", "Nothing in this folder yet")
    );
}

/// dm-173: the number of skeleton rows (`skel-N`) and tiles (`skel-tile-N`) drawn.
fn skeleton_counts(rt: &Runtime<State>) -> (usize, usize) {
    let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
    let numbered = |prefix: &str| {
        keys.iter()
            .filter(|k| k.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())))
            .count()
    };
    (numbered("skel-"), numbered("skel-tile-"))
}

fn backups_waiting(items: usize, grid: bool) -> (Runtime<State>, Arc<AtomicBool>) {
    let arrived = Arc::new(AtomicBool::new(false));
    let mut state = crate::init();
    state.actions.source = Box::new(Places(arrived.clone()));
    let root = crumb("f-b", "Backups");
    state.listing = Listing {
        folder: root.clone(),
        path: vec![Crumb { id: None, name: "Files".into() }, root],
        items: (0..items).map(|i| file(&format!("dev-{i}"), "f-b")).collect(),
    };
    state.show_detail_pane = false;
    if grid {
        crate::frames::global::grid::set(&mut state, true);
    }
    state.tell_folder_shown();
    let mut rt = runtime_of(state);
    settle(&mut rt);
    (rt, arrived)
}

fn places_arrive(rt: &mut Runtime<State>, arrived: &AtomicBool) {
    arrived.store(true, Ordering::SeqCst);
    rt.update(|_, _| {});
    settle(rt);
}

/// A folder pressed in Files, its read out, its row saying `count` items (`None`: the row says nothing).
fn pressed(count: Option<i64>, grid: bool) -> Runtime<State> {
    let mut state = crate::init();
    let (_go, reader) = blocked_reader();
    state.folder_reads.reader = Some(reader);
    let row = first_folder_row(&state);
    state.listing.items[row].child_count = count;
    let mut rt = runtime_of(state);
    rt.update(|s, tx| {
        s.open_row(row, tx);
        if grid {
            crate::frames::global::grid::set(s, true);
        }
    });
    settle(&mut rt);
    settle(&mut rt);
    rt
}

#[test]
fn backups_waiting_for_places_draws_its_six_known_rows_in_the_protected_columns() {
    let (mut rt, arrived) = backups_waiting(6, false);
    assert_eq!(skeleton_counts(&rt).0, 6, "as many skeleton rows as rows in hand");
    assert!(find(&rt, "skel-5-shared").is_some() && find(&rt, "skel-6").is_none());
    let columns = super::protected::columns_of(&rt.state).expect("the protected columns while the places wait");
    assert_eq!(columns[1].title, "Last backup", "the Backups root's own columns");
    assert_eq!(columns[3].title, "Status");
    places_arrive(&mut rt, &arrived);
    assert!(find(&rt, "rows-skeleton").is_none() && find(&rt, "rows").is_some(), "list after, as the skeleton was");
    assert_eq!(super::protected::columns_of(&rt.state).unwrap()[1].title, "Last backup", "the columns did not change");
}

#[test]
fn a_grid_in_backups_draws_tiles_while_the_places_wait_and_after_the_read() {
    // The view switch in Backups: the device list can be a grid (DW-0119 has no Backups exception and
    // `grid_body` never refuses a protected folder), so a grid chosen there is tiles before and after.
    let (mut rt, arrived) = backups_waiting(6, true);
    assert!(find(&rt, "skel-tile-0").is_some() && find(&rt, "rows-skeleton").is_none());
    assert_eq!(skeleton_counts(&rt).1, 6, "six tiles for six devices");
    places_arrive(&mut rt, &arrived);
    assert!(find(&rt, "skel-tile-0").is_none() && find(&rt, "row-0").is_none(), "no list after a grid");
    assert!(find(&rt, "grid-line-dev-0").is_some(), "the tiles are drawn after the read");
}

#[test]
fn a_grid_folder_with_a_known_count_of_five_draws_five_tiles() {
    let rt = pressed(Some(5), true);
    assert!(find(&rt, "skel-tile-0").is_some() && find(&rt, "rows-skeleton").is_none());
    assert_eq!(skeleton_counts(&rt).1, 5);
}

#[test]
fn a_list_folder_with_three_items_draws_three_skeleton_rows() {
    assert_eq!(skeleton_counts(&pressed(Some(3), false)).0, 3);
}

#[test]
fn an_unknown_count_draws_eight_rows_and_one_line_of_tiles() {
    assert_eq!(skeleton_counts(&pressed(None, false)).0, 8);
    let rt = pressed(None, true);
    let columns = rt.state.global.grid.columns.max(1);
    assert_eq!(skeleton_counts(&rt).1, columns, "one line of tiles");
}

#[test]
fn a_big_folder_is_capped_at_a_windows_worth() {
    assert_eq!(skeleton_counts(&pressed(Some(5000), false)).0, 24);
}

#[test]
fn a_read_worker_that_died_leaves_the_error_and_not_an_empty_folder() {
    let mut state = crate::init();
    let reader: super::reread::FolderReader = Arc::new(|_: Option<&str>| panic!("the worker dies"));
    state.folder_reads.reader = Some(reader);
    state.show_folder(Some("f-1".into()));
    assert!(state.folder_reads.opening.is_some());
    let until = Instant::now() + Duration::from_secs(5);
    while state.folder_reads.lost.is_none() && Instant::now() < until {
        assert!(state.folder_reads.take().is_none());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(state.folder_reads.lost, Some(ReadFor::Open));
    assert!(state.folder_reads.opening.is_none(), "no skeleton any more");
    assert!(state.lose_read());
    assert!(state.list_error.is_some(), "the folder says it could not be read, with Try again");
    assert!(!state.lose_read(), "said once");
}

/// The names a worker hands over for a folder that holds `items`, asked for in the order of `sort`.
fn names_read(items: Vec<DriveItem>, sort: Option<super::Sort>) -> Vec<String> {
    let reader = move |_: Option<&str>| {
        let here = crumb("f-1", "Folder");
        let read = Listing {
            folder: here.clone(),
            path: vec![here],
            items: items.clone(),
        };
        (read, None)
    };
    let mut reads = FolderReads {
        reader: Some(Arc::new(reader)),
        ..FolderReads::default()
    };
    assert!(reads.ask_sorted(Some("f-1".into()), None, ReadFor::Open, sort));
    let (_, read, error) = reads.take_within(Duration::from_secs(5)).expect("the worker answers");
    assert!(error.is_none());
    read.items.into_iter().map(|item| item.name).collect()
}

fn named(name: &str, size: Option<i64>) -> DriveItem {
    DriveItem {
        name: name.into(),
        is_folder: size.is_none(),
        size,
        ..file(name, "f-1")
    }
}

#[test]
fn the_worker_hands_the_rows_over_in_the_order_of_the_folder() {
    let items = || {
        vec![
            named("small", Some(1)),
            named("folder", None),
            named("large", Some(300)),
            named("middle", Some(20)),
        ]
    };
    let by_size = super::Sort {
        by: super::SortBy::Size,
        ..super::Sort::default()
    };
    assert_eq!(names_read(items(), Some(by_size)), ["folder", "large", "middle", "small"]);
    assert_eq!(
        names_read(items(), None),
        ["small", "folder", "large", "middle"],
        "without a sort the rows come as they were read"
    );
}

#[test]
fn the_worker_puts_a_name_with_an_accent_at_its_letter() {
    let items = ["Zeta", "Écluse", "alpha"].map(|name| named(name, Some(1))).to_vec();
    assert_eq!(names_read(items, Some(super::Sort::default())), ["alpha", "Écluse", "Zeta"]);
}

#[test]
fn the_root_of_another_account_is_read_behind_an_empty_list() {
    let mut state = crate::init();
    let (go, reader) = blocked_reader();
    state.folder_reads.reader = Some(reader);
    assert!(!state.listing.items.is_empty(), "the rows of the account before");
    super::reset::read_the_root_again(&mut state);
    assert!(state.listing.items.is_empty(), "they are gone at once");
    assert!(state.listing.folder.id.is_none() && state.list_error.is_none());
    assert_eq!(state.folder_reads.pending.as_ref().map(|read| read.kind), Some(ReadFor::Gate));
    assert!(state.skeleton(), "skeleton rows until the answer");
    go.send(()).unwrap();
    let (_, read, error) = state
        .folder_reads
        .take_within(Duration::from_secs(5))
        .expect("the worker answers");
    // As the shell takes the answer of a gate's read.
    state.folder_reads.opening = None;
    (state.listing, state.list_error) = (read, error);
    assert_eq!(state.listing.items[0].id, "a-file", "the rows are there");
    assert!(!state.skeleton());
}
