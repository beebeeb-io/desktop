//! Tests of the files' own pictures in the list and in the details panel: which rows ask for one, what a row shows
//! until it is here, and what the panel's well holds. Helpers are `tests.rs`'s.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use rune::{Pixels, Runtime};

use super::super::details::{Well, well_of};
use super::super::tests::{find, runtime_of, settle};
use crate::State;
use crate::frames::global::grid::ThumbSource;
use crate::source::DriveItem;

/// Which items were asked for a picture, and which were let go.
#[derive(Default)]
struct Log {
    asked: HashSet<String>,
    released: HashSet<String>,
}

/// A source of real pictures: `here` are the ids whose picture has come, in every cut.
struct Real {
    log: Arc<Mutex<Log>>,
    here: HashSet<String>,
}

impl Real {
    fn answer(&self, id: &str) -> Option<Pixels> {
        self.log.lock().unwrap().asked.insert(id.to_string());
        self.here.contains(id).then(Pixels::new)
    }
}

impl ThumbSource for Real {
    fn arrived(&self, id: &str) -> bool {
        self.answer(id).is_some()
    }
    fn video_length(&self, _: &str) -> Option<String> {
        None
    }
    fn pixels(&self, id: &str) -> Option<Pixels> {
        self.answer(id)
    }
    fn release(&self, id: &str) {
        self.log.lock().unwrap().released.insert(id.to_string());
    }
    fn real(&self) -> bool {
        true
    }
    fn whole(&self, id: &str) -> Option<Pixels> {
        self.answer(id)
    }
}

/// Item `i` of a kind that has thumbnails by its name.
fn item(i: usize, ext: &str, mime: &str) -> DriveItem {
    DriveItem {
        id: format!("p{i}"),
        parent_id: None,
        name: format!("IMG_{i:04}.{ext}"),
        is_folder: false,
        size: Some(2_000_000),
        child_count: None,
        modified_at: String::new(),
        mime: Some(mime.to_string()),
        has_thumbnail: true,
        shared_type: None,
        shared_badges: Vec::new(),
        pc_status: None,
        is_protected: false,
    }
}

fn picture(i: usize) -> DriveItem {
    item(i, "jpg", "image/jpeg")
}

fn video(i: usize) -> DriveItem {
    item(i, "mov", "video/quicktime")
}

fn pdf(i: usize) -> DriveItem {
    item(i, "pdf", "application/pdf")
}

/// A list of `items` without the panel, over a real source that has the pictures of `here`.
fn listed(items: Vec<DriveItem>, here: &[&str]) -> (State, Arc<Mutex<Log>>) {
    let log = Arc::new(Mutex::new(Log::default()));
    let mut state = crate::init();
    state.listing.items = items;
    state.list_error = None;
    state.show_detail_pane = false;
    state.clear_selection();
    state.global.grid.thumbs = Box::new(Real {
        log: log.clone(),
        here: here.iter().map(|id| id.to_string()).collect(),
    });
    (state, log)
}

fn has(rt: &Runtime<State>, key: &str) -> bool {
    find(rt, key).is_some()
}

#[test]
fn only_the_rows_around_the_view_ask_for_their_picture() {
    let (state, log) = listed((0..400).map(picture).collect(), &[]);
    let mut rt = runtime_of(state);
    {
        let log = log.lock().unwrap();
        assert!(log.asked.contains("p0"), "the first row asks");
        assert!(!log.asked.contains("p399"), "a row far below asks for nothing");
        assert!(log.asked.len() < 100, "asked for {} of 400", log.asked.len());
    }
    rt.update(|_, tx| tx.scroll_into_view("row-399"));
    settle(&mut rt);
    settle(&mut rt);
    let log = log.lock().unwrap();
    assert!(log.asked.contains("p399"), "the rows scrolled into view ask");
    assert!(log.released.contains("p0"), "a picture far out of view is let go");
    assert!(!log.released.contains("p399"));
}

#[test]
fn a_row_shows_its_kind_until_its_picture_is_here() {
    let (state, _) = listed(vec![picture(0)], &[]);
    assert!(has(&runtime_of(state), "row-0-icon"), "no picture yet: its kind's icon");

    let (state, _) = listed(vec![picture(0), video(1)], &["p0", "p1"]);
    let rt = runtime_of(state);
    assert!(has(&rt, "row-0-tile") && !has(&rt, "row-0-icon"), "the picture alone");
    assert!(has(&rt, "row-1-icon"), "a video's picture has the play mark");
}

#[test]
fn a_pdf_asks_for_nothing_and_shows_its_icon() {
    let (state, log) = listed(vec![pdf(0)], &["p0"]);
    let rt = runtime_of(state);
    assert!(has(&rt, "row-0-icon"));
    assert!(log.lock().unwrap().asked.is_empty());
}

#[test]
fn scrolling_a_folder_of_documents_builds_nothing_again() {
    let (state, _) = listed((0..400).map(pdf).collect(), &[]);
    for start in 0..400 {
        assert!(!state.global.grid.set_rows(start..start + 20, &state.listing.items), "rows from {start}");
    }
    // The same scroll over photos does, once per block of rows.
    let (state, _) = listed((0..400).map(picture).collect(), &[]);
    assert!(!state.global.grid.set_rows(0..20, &state.listing.items), "the first screenful was asked for");
    assert!(state.global.grid.set_rows(200..220, &state.listing.items));
    assert!(!state.global.grid.set_rows(201..221, &state.listing.items), "one row further is the same block");
}

#[test]
fn the_panel_shows_the_selected_photo() {
    let (state, _) = listed(Vec::new(), &["p0", "p2"]);
    assert!(matches!(well_of(&state, &picture(0), true), Well::Picture(_)));
    assert!(matches!(well_of(&state, &picture(1), true), Well::Kind), "its picture is not here yet");
    assert!(matches!(well_of(&state, &pdf(2), true), Well::Page));

    // The board's source has no real pictures: its sample, or a drawn page.
    let board = crate::init();
    assert!(matches!(well_of(&board, &picture(0), true), Well::StandIn));
    assert!(matches!(well_of(&board, &pdf(2), false), Well::Page));
}
