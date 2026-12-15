//! Typing in a document on a Retina screen (dm-152, fa2-typing): 50 keys through the view's host path on a fake helper
//! at 2x DPI with tiles. A key keeps the page on screen and asks, for each tile its dirty rect crosses, only the rows
//! of the tile that rect changed (painted over the copy of the tile the view keeps); the page held under the tiles is
//! asked again when typing pauses, never by a key; the window is asked to draw in the turn each answer arrives; the
//! words are asked once typing pauses. Every byte invented.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use beebeeb_office_protocol::office::{
    Dirty, EditKind, EditOp, Edited, ListKind, Marks, PageRect, ParaStyle, RectPt, TextAlign,
};

use rune::{Env, Key, KeyEvent, Mods, Pixels, Runtime};

use super::*;
use crate::engine_host::office_host::{OfficeState as HostState, Rect};
use crate::frames::office::docs::docs_fixture;
use crate::frames::office::edit::EditUi;
use crate::frames::viewers;
use crate::frames::viewers::source::{OpenError, OpenFile, ViewerSource};
use crate::{State, init};

const DPI: u16 = 192;
const A4: PageSize = PageSize {
    w_pt: 595.0,
    h_pt: 842.0,
};

/// What the helper was asked: the request's number, its page and its region (`None`: the whole page).
type Ask = (u64, u32, Option<Rect>);

#[derive(Default)]
struct Log {
    events: Vec<HostEvent>,
    answers: Vec<HostEdit>,
    /// (id, page, region)
    asked: Vec<(u64, u32, Option<Rect>)>,
    cancels: Vec<u64>,
    stats: usize,
    next: u64,
    /// The byte every delivered picture is made of (a test sets it per revision, to tell which pixels are which).
    fill: u8,
}

#[derive(Clone, Default)]
struct Helper(Arc<Mutex<Log>>);

impl Helper {
    fn log(&self) -> MutexGuard<'_, Log> {
        self.0.lock().unwrap()
    }

    /// The answer to ask `id`: a region as big as it was asked (a whole page, small: nobody reads it), every byte the
    /// log's `fill`.
    fn deliver(&self, id: u64, rect: Option<Rect>) {
        let (w, h) = rect.map_or((8, 8), |r| (r.w, r.h));
        let fill = self.log().fill;
        self.log().events.push(HostEvent::Picture {
            id,
            w,
            h,
            rgba: vec![fill; (w * h * 4) as usize],
            missing_content: false,
        });
    }
}

impl Host for Helper {
    fn state(&self) -> HostState {
        HostState::Pages {
            pages: 1,
            sizes: vec![A4],
        }
    }
    fn poll(&mut self) -> Vec<HostEvent> {
        std::mem::take(&mut self.log().events)
    }
    fn request_page(&mut self, page: u32, _scale: f32, region: Option<Rect>) -> Option<u64> {
        let mut log = self.log();
        let id = log.next;
        log.next += 1;
        log.asked.push((id, page, region));
        Some(id)
    }
    fn request_anchor(&mut self, _: u32, _: u32, _: f32) -> Option<u64> {
        None
    }
    fn cancel(&mut self, id: u64) {
        self.log().cancels.push(id);
    }
    fn request_outline(&mut self) -> bool {
        true
    }
    fn request_stats(&mut self) -> bool {
        self.log().stats += 1;
        true
    }
    fn request_cells(&mut self, _: u32, _: CellRange) -> bool {
        false
    }
    fn retry(&mut self) -> bool {
        false
    }
    fn close(&mut self, _: CloseWhy) {}
    fn edit(&mut self, _op: EditOp) -> Option<u64> {
        let mut log = self.log();
        log.next += 1;
        Some(log.next)
    }
    fn poll_edit(&mut self) -> Vec<HostEdit> {
        std::mem::take(&mut self.log().answers)
    }
}

fn edited(revision: u64, dirty: Dirty) -> Edited {
    Edited {
        content: revision,
        revision,
        caret: None,
        selection: Vec::new(),
        can_undo: true,
        can_redo: false,
        dirty,
        pages: None,
        cells: Vec::new(),
        slides: None,
        marks: Marks {
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            style: ParaStyle::Normal,
            align: TextAlign::Left,
            list: ListKind::None,
        },
    }
}

/// The line strip a key dirties: the top of page one, across its first 270 points (tiles of columns 0 and 1, row 0).
fn strip() -> Dirty {
    Dirty::Rects(vec![PageRect {
        page: 0,
        rect: RectPt {
            x: 20.0,
            y: 20.0,
            w: 250.0,
            h: 18.0,
        },
    }])
}

fn tile(col: u32, row: u32) -> OfficePicture {
    OfficePicture::Tile {
        page: 0,
        zoom_pct: 100,
        dpi: DPI,
        col,
        row,
    }
}

/// The page held under the tiles (what `docs_live` asks at the lowest scale).
fn backdrop() -> OfficePicture {
    OfficePicture::Backdrop { page: 0, dpi: DPI }
}

/// What the window's build asks for one page: every tile (A4 at 2x DPI, 96 pt to the inch: 4 × 5) and the page held under them.
/// How many came back with pixels.
fn build(view: &OfficeView) -> usize {
    let mut shown = usize::from(view.picture(backdrop()).is_some());
    for row in 0..5 {
        for col in 0..4 {
            shown += usize::from(view.picture(tile(col, row)).is_some());
        }
    }
    shown
}

fn open() -> (Helper, OfficeView) {
    let helper = Helper::default();
    let mut view = OfficeView::editing_on(Box::new(helper.clone()), EditKind::Docx);
    // Typing goes on for the whole of a test: a loaded machine's stall between two keys is not a pause.
    view.set_pause(Duration::from_secs(3600));
    view.poll();
    (helper, view)
}

/// Everything asked, answered, and the window's next build after it (the pictures it wants are the ones an edit redraws).
fn settled(helper: &Helper, view: &mut OfficeView) {
    build(view);
    answer_from(helper, view, 0);
    assert_eq!(build(view), 21);
}

/// Answer every ask the helper has not answered since `from`, one poll each: the window is asked to draw at each.
fn answer_from(helper: &Helper, view: &mut OfficeView, from: usize) {
    let asked: Vec<_> = helper.log().asked[from..].to_vec();
    for (id, _, region) in asked {
        helper.deliver(id, region);
        assert!(view.poll().is_some(), "a tile that arrives is drawn in its own turn");
    }
}

/// Where `copy` (a tile of 512 pixels across) holds the pixel at (`x`, `y`) of the tile: its first byte.
fn at(copy: &[u8], x: u32, y: u32) -> u8 {
    copy[((y * 512 + x) * 4) as usize]
}

#[test]
fn fifty_keys_redraw_only_the_dirty_rows_of_the_tiles_and_never_blank_the_page() {
    let (helper, mut view) = open();
    assert!(kinds::uses_tiles(100, DPI));
    assert_eq!(build(&view), 0, "nothing is held before the first answers");
    assert_eq!(helper.log().asked.len(), 21, "20 tiles and the page held under them");
    answer_from(&helper, &mut view, 0);
    assert_eq!(build(&view), 21);

    // The strip's tiles: columns 0 and 1 of row 0 (x 20..270 pt is 53..720 px at scale 2.667; y 20..38 pt is 53..101 px).
    // What is asked of them is the strip and 6 pt round it (x 37..736, y 37..118 down: 81 rows, not the 512 of a tile),
    // in one request for both.
    let (tile_0, tile_1) = (tile(0, 0), tile(1, 0));

    // The words the opening asked for are not the typing's.
    let opened = helper.log().stats;
    for key in 1..=50u64 {
        let before = helper.log().asked.len();
        assert!(view.edit(EditOp::InsertText("x".into())));
        assert!(helper.log().cancels.is_empty(), "a key cancels no ask by itself");
        helper
            .log()
            .answers
            .push(HostEdit::Edited(Box::new(edited(key, strip()))));
        assert!(view.poll().is_some(), "the Edited answer is drawn in its own turn");
        // The window builds again: no tile, and not the page, goes blank between the edit and its new pixels.
        assert_eq!(build(&view), 21, "key {key}: the page stays on screen");
        assert_eq!(view.is_stale(tile_0), Some(true), "the rows are on their way");
        assert_eq!(view.is_stale(tile_1), Some(true), "the rows are on their way");
        let log = helper.log();
        let new = &log.asked[before..];
        assert_eq!(new.len(), 1, "key {key}: one request, for the rows across two tiles");
        let region = new[0].2.expect("a key asks for rows, never for a page");
        assert!(
            region.x == 37 && region.y == 37 && region.h == 81 && region.w > 600 && region.w < 720,
            "key {key}: the rows of the strip only, across the two tiles, not a tile or a page: {region:?}"
        );
        drop(log);
        helper.log().fill = key as u8;
        answer_from(&helper, &mut view, before);
        assert_eq!(build(&view), 21);
        assert_eq!(
            view.is_stale(tile_0),
            Some(false),
            "the rows landed: the tile is the document again"
        );
        assert_eq!(view.is_stale(tile_1), Some(false));
        assert_eq!(
            helper.log().asked.len(),
            before + 1,
            "an answered request is not asked again"
        );
        // The copies of the tiles have the new rows and the old pixels everywhere else.
        let copy = view.held_copy(tile_0).expect("a tile of an editor keeps its pixels");
        assert_eq!(at(&copy, 100, 60), key as u8, "key {key}: the rows are the key's");
        assert_eq!(at(&copy, 100, 36), 0, "the row above the rows is as it was");
        assert_eq!(at(&copy, 100, 118), 0, "the row under the rows is as it was");
        assert_eq!(at(&copy, 20, 60), 0, "the columns left of the strip are as they were");
        let copy = view.held_copy(tile_1).expect("a copy");
        assert_eq!(
            at(&copy, 100, 60),
            key as u8,
            "the second tile is painted from the same answer"
        );
        assert_eq!(at(&copy, 300, 60), 0, "right of the strip (x 736) it is as it was");
    }
    assert_eq!(view.samples.len(), 50, "one key-to-pixels time per key");
    assert_eq!(helper.log().stats, opened, "no stats per key");
    let held_page = helper.log().asked.len();
    std::thread::sleep(STATS_PAUSE + Duration::from_millis(80));
    view.poll();
    view.poll();
    assert_eq!(helper.log().stats, opened + 1, "one stats request after the pause");
    // Typing paused: the page held under the tiles, stale since the first key, is asked again, whole and once.
    let log = helper.log();
    assert_eq!(log.asked.len(), held_page + 1, "one whole page once typing paused");
    assert_eq!(log.asked[held_page].2, None);
}

#[test]
fn an_edit_ends_the_asks_it_hits_and_leaves_the_others_running() {
    let (helper, mut view) = open();
    build(&view);
    // Everything is on its way: the key's strip hits two tiles. The page held under them is not a tile: its ask is
    // left to land (stale), not ended.
    assert!(view.edit(EditOp::InsertText("x".into())));
    let (mut hit, mut left) = (Vec::<u64>::new(), Vec::<u64>::new());
    for (id, _, region) in helper.log().asked.iter() {
        if region.is_some_and(|r| r.y == 0 && (r.x == 0 || r.x == 512)) {
            hit.push(*id);
        } else {
            left.push(*id);
        }
    }
    assert_eq!((hit.len(), left.len()), (2, 19));
    helper
        .log()
        .answers
        .push(HostEdit::Edited(Box::new(edited(1, strip()))));
    view.poll();
    let cancels = helper.log().cancels.clone();
    assert!(hit.iter().all(|id| cancels.contains(id)), "the asks the strip hits end");
    assert!(left.iter().all(|id| !cancels.contains(id)), "the others are left alone");
}

#[test]
fn a_redraw_of_everything_keeps_the_pixels_until_the_new_ones_land() {
    let (helper, mut view) = open();
    settled(&helper, &mut view);
    let before = helper.log().asked.len();
    assert!(view.edit(EditOp::InsertText("x".into())));
    helper
        .log()
        .answers
        .push(HostEdit::Edited(Box::new(edited(1, Dirty::All))));
    assert!(view.poll().is_some());
    assert_eq!(build(&view), 21, "nothing blank");
    let log = helper.log();
    assert_eq!(log.asked.len() - before, 20, "every tile is asked again, whole");
    assert!(
        log.asked[before..]
            .iter()
            .all(|(_, _, region)| region.is_some_and(|r| r.x % 512 == 0 && r.y % 512 == 0)),
        "whole tiles, from their corners, not rows, when everything changed"
    );
}

/// What a key typed over a tile whose rows have not landed yet does: the tile is not the document, so rows would be
/// painted over pixels that are not the ones they belong to. It is asked whole (the rows in flight end).
#[test]
fn a_key_over_a_tile_with_rows_on_their_way_asks_the_tile_whole() {
    let (helper, mut view) = open();
    settled(&helper, &mut view);
    let tile_0 = tile(0, 0);
    // Key one: its rows are asked, and not answered.
    assert!(view.edit(EditOp::InsertText("x".into())));
    helper
        .log()
        .answers
        .push(HostEdit::Edited(Box::new(edited(1, strip()))));
    view.poll();
    build(&view);
    let first: Vec<Ask> = helper.log().asked[21..].to_vec();
    assert_eq!(first.len(), 1);
    assert!(
        first.iter().all(|(_, _, region)| region.is_some_and(|r| r.h == 81)),
        "rows, not tiles: {first:?}"
    );
    // Key two comes before they do.
    assert!(view.edit(EditOp::InsertText("y".into())));
    helper
        .log()
        .answers
        .push(HostEdit::Edited(Box::new(edited(2, strip()))));
    view.poll();
    let log = helper.log();
    let second = &log.asked[22..];
    assert_eq!(second.len(), 2, "the two tiles again");
    assert!(
        second
            .iter()
            .all(|(_, _, region)| region.is_some_and(|r| r.w * r.h > 200_000 || (r.h == 512 && r.w >= 200))),
        "whole tiles: {second:?}"
    );
    assert!(
        first.iter().all(|(id, _, _)| log.cancels.contains(id)),
        "the rows of key one end, their tile is asked whole"
    );
    drop(log);
    assert_eq!(view.is_stale(tile_0), Some(true));
    helper.log().fill = 9;
    // The two whole tiles come (the rows that ended are not answered: nobody waits for them).
    answer_from(&helper, &mut view, 22);
    assert_eq!(view.is_stale(tile_0), Some(false));
    let copy = view.held_copy(tile_0).expect("a copy");
    assert_eq!(
        (at(&copy, 100, 60), at(&copy, 100, 400), at(&copy, 20, 5)),
        (9, 9, 9),
        "the tile is whole, from one picture"
    );
}

/// A dirty strip that is most of a tile is not worth its rows: the tile is asked whole, as before.
#[test]
fn a_tall_strip_asks_the_tile_whole() {
    let (helper, mut view) = open();
    settled(&helper, &mut view);
    let tall = Dirty::Rects(vec![PageRect {
        page: 0,
        rect: RectPt {
            x: 20.0,
            y: 20.0,
            w: 100.0,
            h: 150.0,
        },
    }]);
    assert!(view.edit(EditOp::InsertText("x".into())));
    helper.log().answers.push(HostEdit::Edited(Box::new(edited(1, tall))));
    view.poll();
    let log = helper.log();
    let new = &log.asked[21..];
    assert!(!new.is_empty());
    assert!(
        new.iter().all(|(_, _, region)| region.is_some_and(|r| r.h > 256)),
        "a strip of 150 pt (400 rows) is most of a tile: {new:?}"
    );
}

/// Rows that do not come as asked leave the tiles stale, and the window asks them whole.
#[test]
fn rows_that_do_not_come_as_asked_leave_the_tiles_stale_and_they_are_asked_whole() {
    let (helper, mut view) = open();
    settled(&helper, &mut view);
    let (tile_0, tile_1) = (tile(0, 0), tile(1, 0));
    assert!(view.edit(EditOp::InsertText("x".into())));
    helper
        .log()
        .answers
        .push(HostEdit::Edited(Box::new(edited(1, strip()))));
    view.poll();
    build(&view);
    let (id, _, region) = helper.log().asked[21];
    // The helper answers with the wrong size.
    let region = region.expect("rows");
    helper.deliver(
        id,
        Some(Rect {
            w: region.w,
            h: region.h - 1,
            ..region
        }),
    );
    view.poll();
    assert_eq!(
        view.is_stale(tile_0),
        Some(true),
        "nothing was painted: the tile is still stale"
    );
    assert_eq!(view.is_stale(tile_1), Some(true));
    // The next build asks them whole, not by rows.
    let before = helper.log().asked.len();
    build(&view);
    let log = helper.log();
    let whole = |col: u32| {
        log.asked[before..]
            .iter()
            .any(|(_, _, region)| region.is_some_and(|r| r.x == col * 512 && r.y == 0 && r.w == 512 && r.h == 512))
    };
    assert!(whole(0) && whole(1), "both tiles, whole: {:?}", &log.asked[before..]);
}

/// A rect on a tile's edge, within the margin of the next: that tile is redrawn too (the ink of a glyph reaches past
/// the line's box), by the same request.
#[test]
fn a_dirty_strip_within_the_margin_of_the_next_tile_redraws_it_too() {
    let (helper, mut view) = open();
    settled(&helper, &mut view);
    // y 188..190 pt is 501..506 px (tile row 0 ends at 512): 6 pt of margin (16 px) reaches into row 1.
    let edge = Dirty::Rects(vec![PageRect {
        page: 0,
        rect: RectPt {
            x: 20.0,
            y: 188.0,
            w: 50.0,
            h: 2.0,
        },
    }]);
    assert!(view.edit(EditOp::InsertText("x".into())));
    helper.log().answers.push(HostEdit::Edited(Box::new(edited(1, edge))));
    view.poll();
    let asked: Vec<Ask> = helper.log().asked[21..].to_vec();
    assert_eq!(asked.len(), 1, "one request for the two tiles: {asked:?}");
    let region = asked[0].2.expect("rows");
    assert!(
        region.y < 512 && region.y + region.h > 512,
        "the rows cross the edge of tile row 0: {region:?}"
    );
    build(&view);
    helper.log().fill = 5;
    answer_from(&helper, &mut view, 21);
    // The same answer painted rows of the tile above the edge and rows of the tile below it.
    assert_eq!(at(&view.held_copy(tile(0, 0)).expect("a copy"), 100, 500), 5);
    assert_eq!(at(&view.held_copy(tile(0, 1)).expect("a copy"), 100, 5), 5);
    assert_eq!(
        at(&view.held_copy(tile(0, 1)).expect("a copy"), 100, 30),
        0,
        "below the rows it is as it was"
    );
}

/// A page held under the tiles whose ask was still on its way when a key was typed lands stale: it is asked again
/// when typing pauses, and the key does not wait for it.
#[test]
fn a_page_held_under_the_tiles_that_lands_after_a_key_is_stale() {
    let (helper, mut view) = open();
    build(&view);
    // Nothing answered yet; a key; the page held under the tiles is not ended by it.
    assert!(view.edit(EditOp::InsertText("x".into())));
    helper
        .log()
        .answers
        .push(HostEdit::Edited(Box::new(edited(1, strip()))));
    view.poll();
    let page_ask = helper
        .log()
        .asked
        .iter()
        .find(|(_, _, region)| region.is_none())
        .map(|ask| ask.0)
        .expect("asked");
    assert!(
        !helper.log().cancels.contains(&page_ask),
        "the page held under the tiles is left to land"
    );
    helper.deliver(page_ask, None);
    view.poll();
    assert_eq!(view.is_stale(backdrop()), Some(true), "it was asked before the key");
}

// ---------------------------------------------------------------------------------------------------------------
// The stderr line (mac-264): 30 keys at 100 % and at the page-fit 146 %, and a dropped picture answer.
// ---------------------------------------------------------------------------------------------------------------

/// What the window of 1512x982 points at DPI 192 asks at `zoom`: the page held under the tiles, and the tiles of the
/// columns and rows it shows (the page at 146 % is 5 columns of tiles wide; the window shows its first 4 rows).
fn wants(view: &OfficeView, zoom: u16) -> usize {
    let (cols, rows) = if zoom == 100 { (4, 5) } else { (5, 4) };
    let page = backdrop();
    let mut shown = usize::from(view.picture(page).is_some());
    for row in 0..rows {
        for col in 0..cols {
            let key = OfficePicture::Tile {
                page: 0,
                zoom_pct: zoom,
                dpi: DPI,
                col,
                row,
            };
            shown += usize::from(view.picture(key).is_some());
        }
    }
    shown
}

/// Type `keys` keys at `zoom` through the host path, answering every ask (but the first of key `drop`, when given);
/// the stderr line the view wrote at its close.
fn typed_line(zoom: u16, keys: u64, drop: Option<u64>) -> String {
    typed_line_from(zoom, keys, drop, false)
}

/// As [`typed_line`]; `left_behind`: the window was at 100 % first, and its asks there are never answered.
fn typed_line_from(zoom: u16, keys: u64, drop: Option<u64>, left_behind: bool) -> String {
    crate::office_log::last_typing_line();
    let (helper, mut view) = open();
    let first = if left_behind {
        wants(&view, 100);
        helper.log().asked.len()
    } else {
        0
    };
    wants(&view, zoom);
    let answer = |helper: &Helper, view: &mut OfficeView, from: usize, skip: bool| {
        let asked: Vec<_> = helper.log().asked[from..].to_vec();
        for (n, (id, _, region)) in asked.into_iter().enumerate() {
            if skip && n == 0 {
                continue;
            }
            helper.deliver(id, region);
            view.poll();
        }
    };
    answer(&helper, &mut view, first, false);
    for key in 1..=keys {
        let before = helper.log().asked.len();
        assert!(view.edit(EditOp::InsertText("x".into())));
        helper
            .log()
            .answers
            .push(HostEdit::Edited(Box::new(edited(key, strip()))));
        view.poll();
        wants(&view, zoom);
        answer(&helper, &mut view, before, drop == Some(key));
        wants(&view, zoom);
    }
    if drop.is_some() {
        std::thread::sleep(LOST_AFTER + Duration::from_millis(100));
        view.poll();
    }
    view.close(CloseWhy::Closed);
    crate::office_log::last_typing_line().expect("the line is on stderr")
}

#[test]
fn thirty_keys_at_100_percent_print_the_stderr_line() {
    let line = typed_line(100, 30, None);
    assert!(
        line.starts_with("office typing: key to pixels presses=30 lost=0 p50_ms="),
        "{line}"
    );
}

#[test]
fn thirty_keys_at_page_fit_146_print_the_stderr_line() {
    let line = typed_line(146, 30, None);
    assert!(
        line.starts_with("office typing: key to pixels presses=30 lost=0 p50_ms="),
        "{line}"
    );
}

#[test]
fn a_dropped_picture_answer_is_lost_not_silent() {
    // The last key's first tile never arrives (a later key would ask it again).
    let line = typed_line(146, 30, Some(30));
    assert!(
        line.starts_with("office typing: key to pixels presses=29 lost=1 p50_ms="),
        "{line}"
    );
}

#[test]
fn asks_left_at_the_old_zoom_do_not_keep_a_key_waiting() {
    // Zoom moved from 100 % to the page fit with the 100 % pictures still on their way: an edit ends them and asks them
    // again, nobody wants them, they are cancelled: the key must not wait for them.
    let line = typed_line_from(146, 30, None, true);
    assert!(
        line.starts_with("office typing: key to pixels presses=30 lost=0 p50_ms="),
        "{line}"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// The window typing into a document, the work counted (fa2-typing): the real window (what it asks of the view, a key's
// handlers, the shell's poll) over the real view on the fake helper, on a Retina screen. The helper's answers are timed
// by nothing here: a machine's load stretches a wall clock, not the number of pictures and pixels a key asks for, so
// that is what is held to a budget.
// ---------------------------------------------------------------------------------------------------------------

/// The open document as the window's source: its questions, put to the view.
struct WindowSource {
    file: OpenFile,
    view: Rc<RefCell<OfficeView>>,
}

impl ViewerSource for WindowSource {
    fn open(&mut self, _id: &str) -> Result<OpenFile, OpenError> {
        Ok(self.file.clone())
    }
    fn poll(&mut self, _id: &str) -> Option<crate::frames::viewers::source::Body> {
        self.view.borrow_mut().poll()
    }
    fn cancel(&mut self, _id: &str) {}
    fn retry(&mut self, _id: &str) -> Result<OpenFile, OpenError> {
        Ok(self.file.clone())
    }
    fn office_live(&self) -> bool {
        true
    }
    fn can_edit(&self, _id: &str) -> bool {
        true
    }
    fn edit(&mut self, _id: &str, op: EditOp) -> bool {
        self.view.borrow_mut().edit(op)
    }
    fn poll_edit(&mut self, _id: &str) -> Option<crate::frames::viewers::source::EditAnswer> {
        self.view.borrow_mut().next_answer()
    }
    fn office_picture(&self, _id: &str, which: OfficePicture) -> Option<Pixels> {
        self.view.borrow().picture(which)
    }
}

struct Window {
    rt: Runtime<State>,
    helper: Helper,
    view: Rc<RefCell<OfficeView>>,
    /// How many of the helper's asks have been answered.
    answered: usize,
    revision: u64,
}

/// One page at 100 % on a Retina screen (DPI 192: the page is drawn in tiles), the page area with the keyboard.
fn window() -> Window {
    let (helper, view) = open();
    let body = view.body_now();
    let view = Rc::new(RefCell::new(view));
    let mut file = docs_fixture::file(false);
    file.body = body;
    let id = file.id.clone();
    let mut state = init();
    let source = WindowSource {
        file,
        view: view.clone(),
    };
    assert!(viewers::open_from(&mut state, Box::new(source), &id));
    let ui = viewers::ui(&mut state).expect("open");
    ui.office.edit = Some(EditUi::new(EditKind::Docx));
    if let crate::frames::viewers::source::Body::Doc(doc) = &mut ui.file.body {
        doc.fit = false;
        doc.view.zoom = 100;
    }
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, crate::view, (1278.0, 798.0), env);
    rt.on_key = Some(crate::shell::host::on_key);
    rt.poll = Some(crate::shell::host::poll);
    rt.frame(0.0);
    rt.frame(0.016);
    rt.update(|_, tx| crate::frames::office::edit::word::focus(tx));
    rt.frame(0.016);
    Window {
        rt,
        helper,
        view,
        answered: 0,
        revision: 0,
    }
}

impl Window {
    /// Answer every ask the helper has not answered, one frame after each (each arrives in a turn of its own), until
    /// the window asks for nothing more.
    fn answer_all(&mut self) {
        for _ in 0..10 {
            let asked: Vec<Ask> = self.helper.log().asked[self.answered..].to_vec();
            if asked.is_empty() {
                return;
            }
            self.answered += asked.len();
            for (id, _, region) in asked {
                self.helper.deliver(id, region);
                self.rt.frame(0.016);
            }
            self.rt.frame(0.016);
        }
        panic!("the window keeps asking");
    }

    /// One key typed on the line the strip names: every ask it caused, answered.
    fn key(&mut self) -> Vec<Ask> {
        let before = self.helper.log().asked.len();
        self.revision += 1;
        self.helper.log().fill = self.revision as u8;
        self.rt.key(KeyEvent {
            key: Key::Text("x".into()),
            mods: Mods::default(),
        });
        self.rt.frame(0.016);
        self.helper
            .log()
            .answers
            .push(HostEdit::Edited(Box::new(edited(self.revision, strip()))));
        self.rt.frame(0.016);
        self.rt.frame(0.016);
        self.answer_all();
        self.helper.log().asked[before..].to_vec()
    }

    /// The asks since `from` that were of a whole page.
    fn whole_pages_since(&self, from: usize) -> usize {
        self.helper.log().asked[from..]
            .iter()
            .filter(|(_, _, region)| region.is_none())
            .count()
    }
}

/// The key of the test, step by step: the key pressed (and the frame it asks for), the editor's answer to it, the
/// pictures that come.
impl Window {
    /// A key typed: whether the frame it asked for drew anything.
    fn press(&mut self) -> bool {
        self.revision += 1;
        self.helper.log().fill = self.revision as u8;
        self.rt.key(KeyEvent {
            key: Key::Text("x".into()),
            mods: Mods::default(),
        });
        self.rt.frame(0.016)
    }

    /// The editor answers the key (the strip's rows redrawn): whether the frame that takes it in drew anything.
    fn answered(&mut self, dirty: Dirty) -> bool {
        self.helper
            .log()
            .answers
            .push(HostEdit::Edited(Box::new(edited(self.revision, dirty))));
        self.rt.frame(0.016)
    }

    /// The pictures asked since `from`, delivered: whether the frame that takes the last in drew anything.
    fn delivered(&mut self, from: usize) -> bool {
        let asked: Vec<Ask> = self.helper.log().asked[from..].to_vec();
        self.answered = self.answered.max(from + asked.len());
        let mut drew = false;
        for (id, _, region) in asked {
            self.helper.deliver(id, region);
            drew = self.rt.frame(0.016);
        }
        drew
    }

    /// The revision of the editor's last answer the window took in.
    fn shown_revision(&mut self) -> u64 {
        viewers::ui(&mut self.rt.state)
            .and_then(|ui| ui.office.edit.as_ref())
            .map_or(0, |edit| edit.revision)
    }
}

/// The pixels an ask is for: its region, or the whole page at 100 % on this screen.
fn pixels_of(ask: &Ask) -> u64 {
    match ask.2 {
        Some(region) => u64::from(region.w) * u64::from(region.h),
        None => {
            let (w, h) = check::page_pixels(&A4, scale_of(100, DPI)).expect("a page");
            u64::from(w) * u64::from(h)
        }
    }
}

/// What a key may ask of the helper, in pixels: the rows of its line across the tiles it crosses (a few tens of rows
/// of 1,587 pixels), never a page (3.5 million) or the tiles it crosses whole (a million).
const KEY_BUDGET_PX: u64 = 200_000;

#[test]
fn a_typed_key_asks_for_the_rows_it_changed_and_never_a_page() {
    let mut window = window();
    window.answer_all();
    assert!(window.helper.log().asked.len() >= 20, "the page is drawn in tiles");
    for key in 1..=12 {
        let asked = window.key();
        assert!(!asked.is_empty(), "key {key} redrew nothing");
        assert!(
            asked.iter().all(|(_, _, region)| region.is_some()),
            "key {key} asked for a whole page: {asked:?}"
        );
        assert!(asked.len() <= 2, "key {key} made {} requests: {asked:?}", asked.len());
        let pixels: u64 = asked.iter().map(pixels_of).sum();
        assert!(
            pixels <= KEY_BUDGET_PX,
            "key {key} asked for {pixels} pixels (budget {KEY_BUDGET_PX}): {asked:?}"
        );
    }
}

#[test]
fn the_page_held_under_the_tiles_is_redrawn_once_when_typing_pauses() {
    let mut window = window();
    window.answer_all();
    let from = window.helper.log().asked.len();
    for _ in 0..5 {
        window.key();
    }
    assert_eq!(
        window.whole_pages_since(from),
        0,
        "no whole page while keys are being typed"
    );
    std::thread::sleep(STATS_PAUSE + Duration::from_millis(150));
    window.rt.frame(0.016);
    window.rt.frame(0.016);
    assert_eq!(window.whole_pages_since(from), 1, "one whole page once typing paused");
    window.answer_all();
    window.rt.frame(0.016);
    assert_eq!(window.whole_pages_since(from), 1, "and not again");
    let _ = &window.view;
}

/// A key that only goes to the editor changes nothing the window shows: no frame is committed for it, so none is waited
/// for (on the display) when its answer comes.
#[test]
fn a_key_that_only_goes_to_the_editor_commits_no_frame() {
    let mut window = window();
    window.answer_all();
    window.rt.frame(0.016);
    let before = window.rt.stats.commits;
    window.press();
    assert_eq!(window.rt.stats.commits, before, "the key committed a frame");
}

/// The editor's answer to a key is kept from the window while the pictures it redrew are on their way, and drawn with
/// them: the caret and the new pixels come in one frame, and no frame is drawn between the key and its pixels.
#[test]
fn the_answer_to_a_key_is_drawn_with_its_pixels_in_one_frame() {
    let mut window = window();
    window.view.borrow().set_hold(Some(Duration::from_secs(30)));
    window.answer_all();
    window.rt.frame(0.016);
    let before = window.shown_revision();
    let commits = window.rt.stats.commits;
    assert!(!window.press());
    let from = window.helper.log().asked.len();
    assert!(!window.answered(strip()), "the answer was drawn before its pixels");
    assert_eq!(
        window.shown_revision(),
        before,
        "the window has not taken the answer in yet"
    );
    assert!(window.view.borrow().held_for().is_some(), "the answer is being kept");
    assert!(window.helper.log().asked.len() > from, "the pixels were asked at once");
    assert!(window.delivered(from), "the pixels' frame drew");
    assert_eq!(window.shown_revision(), window.revision, "the answer came with them");
    assert!(window.view.borrow().held_for().is_none());
    // From the key to its pixels, one frame was committed (before: the key's, the answer's, and then the pixels').
    assert_eq!(
        window.rt.stats.commits - commits,
        1,
        "frames committed from the key to its pixels"
    );
}

/// The pixels may never come: the answer is kept for the hold and no longer, and the window is told when (the source's
/// `next_check` says how long is left).
#[test]
fn the_answer_to_a_key_waits_for_its_pixels_for_the_hold_and_no_longer() {
    let mut window = window();
    window.view.borrow().set_hold(Some(Duration::from_millis(60)));
    window.answer_all();
    window.rt.frame(0.016);
    let before = window.shown_revision();
    window.press();
    assert!(!window.answered(strip()));
    let left = window.view.borrow().held_for().expect("kept");
    assert!(left <= Duration::from_millis(60), "{left:?}");
    assert_eq!(window.shown_revision(), before);
    std::thread::sleep(Duration::from_millis(80));
    assert!(window.view.borrow().held_for().is_none(), "the hold ran out");
    assert!(
        window.rt.frame(0.016),
        "the answer is drawn with the pixels that were not drawn yet"
    );
    assert_eq!(window.shown_revision(), window.revision);
}

/// An answer that redraws nothing (a caret that moved on its line, a selection) is not kept: its pixels are not coming.
#[test]
fn an_answer_that_redraws_nothing_is_not_kept() {
    let mut window = window();
    window.view.borrow().set_hold(Some(Duration::from_secs(30)));
    window.answer_all();
    window.rt.frame(0.016);
    window.press();
    assert!(window.answered(Dirty::Rects(Vec::new())), "drawn in its own frame");
    assert_eq!(window.shown_revision(), window.revision);
    assert!(window.view.borrow().held_for().is_none());
}

// ---------------------------------------------------------------------------------------------------------------
// Where a key's time goes, measured: the view over the real helper (fa2-typing)
// ---------------------------------------------------------------------------------------------------------------

/// What one typing session through the real helper came to.
#[cfg(target_os = "macos")]
struct Session {
    /// Each key's key-to-pixels time, in ms.
    times: Vec<u64>,
    /// The pictures the keys asked of the helper, and their pixels.
    asks: u64,
    px: u64,
    /// The CPU time of the keys (ms): this process (the view, the host's threads), and the helper's.
    app_cpu: f64,
    helper_cpu: f64,
}

/// This process's CPU time (user and system), in ms.
#[cfg(target_os = "macos")]
fn own_cpu_ms() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `usage` is a writable `rusage`; `RUSAGE_SELF` takes no other argument.
    let read = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    assert_eq!(read, 0, "getrusage");
    // SAFETY: filled by the call above.
    let usage = unsafe { usage.assume_init() };
    let ms = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
    ms(usage.ru_utime) + ms(usage.ru_stime)
}

/// The CPU time of this process's child `helper` (ms), from `ps` (10 ms steps).
#[cfg(target_os = "macos")]
fn child_cpu_ms(name: &str) -> f64 {
    let me = std::process::id().to_string();
    let listed = std::process::Command::new("ps")
        .args(["-ax", "-o", "pid=,ppid=,cputime=,command="])
        .output()
        .expect("ps");
    let text = String::from_utf8_lossy(&listed.stdout).into_owned();
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let (_pid, ppid, cpu) = (words.next()?, words.next()?, words.next()?);
            let command: Vec<&str> = words.collect();
            (ppid == me && command.iter().any(|word| word.ends_with(name))).then(|| {
                // [[dd-]hh:]mm:ss.cc
                let clock = cpu.rsplit('-').next().unwrap_or(cpu);
                clock
                    .split(':')
                    .fold(0.0, |total, part| total * 60.0 + part.parse::<f64>().unwrap_or(0.0))
                    * 1000.0
            })
        })
        .sum()
}

/// One typing session through the real helper: `keys` keys typed 35 ms apart at the end of the text of a page drawn in
/// tiles at DPI 192, the view polled and asked what the window asks as the window's loop does (no frame is drawn).
/// `legacy`: the redraw of before fa2-typing (whole tiles, and the page held under them, with every key).
#[cfg(target_os = "macos")]
fn real_session(helper: &std::path::Path, bytes: &[u8], legacy: bool, keys: usize) -> Session {
    use crate::frames::viewers::source::Body;
    let mut view = OfficeView::open_edit(
        helper,
        EditKind::Docx,
        Zeroizing::new(bytes.to_vec()),
        Arc::new(|| {}),
        None,
    );
    view.set_pause(Duration::from_secs(3600));
    view.set_legacy_redraw(legacy);
    let began = std::time::Instant::now();
    loop {
        if matches!(view.poll(), Some(Body::Doc(_))) {
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "the helper did not open the document"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // What the window holds of the page when typing starts: its 20 tiles and the page under them.
    let began = std::time::Instant::now();
    while view.held_pictures().0 < 21 {
        view.poll();
        build(&view);
        assert!(began.elapsed() < Duration::from_secs(60), "the page did not come");
        std::thread::sleep(Duration::from_millis(1));
    }
    // The caret at the end of the text: what is typed there changes the last line, as at the end of a line.
    assert!(view.edit(EditOp::Move {
        to: beebeeb_office_protocol::office::Motion::DocEnd,
        extend: false
    }));
    let settle = std::time::Instant::now();
    while settle.elapsed() < Duration::from_millis(300) {
        view.poll();
        build(&view);
        while view.next_answer().is_some() {}
        std::thread::sleep(Duration::from_millis(2));
    }
    let skip = view.samples.len();
    let (app0, helper0) = (own_cpu_ms(), child_cpu_ms(crate::engine_host::office_host::HELPER_EXE));
    let asked0 = view.asked_total.get();
    let letters = b"abcdefghijklmnopqrstuvwxyz";
    for key in 0..keys {
        let (sent, done) = (std::time::Instant::now(), view.samples.len());
        assert!(
            view.edit(EditOp::InsertText((letters[key % 26] as char).to_string())),
            "a key is taken"
        );
        while view.samples.len() == done && sent.elapsed() < Duration::from_secs(3) {
            view.poll();
            build(&view);
            while view.next_answer().is_some() {}
            std::thread::sleep(Duration::from_micros(200));
        }
        // The next key, 35 ms after this one (the lane's driver), the window going on meanwhile.
        while sent.elapsed() < Duration::from_millis(35) {
            view.poll();
            build(&view);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let (app1, helper1) = (own_cpu_ms(), child_cpu_ms(crate::engine_host::office_host::HELPER_EXE));
    let asked1 = view.asked_total.get();
    let times = view.samples[skip..].to_vec();
    view.close(CloseWhy::Closed);
    Session {
        times,
        asks: asked1.0 - asked0.0,
        px: asked1.1 - asked0.1,
        app_cpu: app1 - app0,
        helper_cpu: helper1 - helper0,
    }
}

/// The same typing, before and after, alternately, through the real helper: `BB_OFFICE_HELPER` names the helper (the
/// release build of `native/beebeeb-office-render`). Run niced and alone, and read with the host's load:
/// `BB_OFFICE_HELPER=... cargo test typing_through_the_real_helper -- --ignored --nocapture --test-threads=1`.
/// Wall times follow the load; the CPU of the keys (this process's and the helper's) and the work they asked for do not.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "a measurement, not a check: the real helper (BB_OFFICE_HELPER) on a Retina page"]
fn typing_through_the_real_helper_before_and_after() {
    let helper = std::path::PathBuf::from(
        std::env::var_os("BB_OFFICE_HELPER").expect("BB_OFFICE_HELPER names the real helper (release build)"),
    );
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../beebeeb-office-render/tests/fixtures");
    let bytes = std::fs::read(fixtures.join("letter-1.docx")).expect("a fixture of the helper's tests");
    let keys = 40;
    let rank = |times: &mut Vec<u64>, per_cent: usize| {
        times.sort_unstable();
        times[((times.len() - 1) * per_cent).div_ceil(100)]
    };
    for round in 1..=4 {
        for legacy in [true, false] {
            let mut run = real_session(&helper, &bytes, legacy, keys);
            let done = run.times.len().max(1);
            let (p50, p95) = (rank(&mut run.times, 50), rank(&mut run.times, 95));
            println!(
                "typing_real round {round} {}: keys {done}/{keys} wall p50 {p50} ms p95 {p95} ms | per key: asks {:.1}, {} kpx, \
                 cpu app {:.2} ms + helper {:.2} ms = {:.2} ms",
                if legacy { "before" } else { "after " },
                run.asks as f64 / done as f64,
                run.px / done as u64 / 1000,
                run.app_cpu / done as f64,
                run.helper_cpu / done as f64,
                (run.app_cpu + run.helper_cpu) / done as f64,
            );
        }
    }
}

/// What one render request costs the helper and this process whatever its size, and what a pixel adds: `BB_OFFICE_HELPER`.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "a measurement, not a check: the real helper (BB_OFFICE_HELPER)"]
fn what_a_render_request_costs_through_the_real_helper() {
    use crate::engine_host::office_host::{Event, OfficeHost, OfficeState};
    let helper = std::path::PathBuf::from(std::env::var_os("BB_OFFICE_HELPER").expect("BB_OFFICE_HELPER"));
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../beebeeb-office-render/tests/fixtures");
    let bytes = std::fs::read(fixtures.join("letter-1.docx")).expect("a fixture");
    let mut host = OfficeHost::open_edit(&helper, EditKind::Docx, Zeroizing::new(bytes), Arc::new(|| {}));
    let began = std::time::Instant::now();
    while !matches!(host.state(), OfficeState::Pages { .. }) {
        host.poll();
        assert!(began.elapsed() < Duration::from_secs(60), "open");
        std::thread::sleep(Duration::from_millis(5));
    }
    let scale = scale_of(100, DPI);
    for (w, h) in [(16u32, 16u32), (512, 40), (1632, 80), (512, 512)] {
        for _ in 0..3 {
            let n = 150;
            let (app0, helper0, wall0) = (
                own_cpu_ms(),
                child_cpu_ms(crate::engine_host::office_host::HELPER_EXE),
                std::time::Instant::now(),
            );
            for _ in 0..n {
                let id = host
                    .request_page(0, scale, Some(Rect { x: 0, y: 100, w, h }))
                    .expect("asked");
                let mut got = false;
                while !got {
                    for event in host.poll() {
                        if let Event::Page { id: answered, .. } = event {
                            got = got || answered == id;
                        }
                    }
                    std::hint::spin_loop();
                }
            }
            let (app1, helper1, wall1) = (
                own_cpu_ms(),
                child_cpu_ms(crate::engine_host::office_host::HELPER_EXE),
                wall0.elapsed(),
            );
            println!(
                "request {w}x{h} ({} kpx): wall {:.2} ms, app cpu {:.3} ms, helper cpu {:.3} ms (per request, {n} in a row)",
                w * h / 1000,
                wall1.as_secs_f64() * 1000.0 / n as f64,
                (app1 - app0) / n as f64,
                (helper1 - helper0) / n as f64,
            );
        }
    }
}
