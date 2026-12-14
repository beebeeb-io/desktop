//! Typing in a document on a Retina screen (dm-152): 50 keys through the view's host path on a fake helper at 2x DPI
//! with tiles. A key keeps the page on screen, re-asks only the tiles (and the page held under them) that its dirty
//! rect hits, and the window is asked to draw in the turn each answer arrives; the words are asked once typing
//! pauses. Every byte invented.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use beebeeb_office_protocol::office::{
    Dirty, EditKind, EditOp, Edited, ListKind, Marks, PageRect, ParaStyle, RectPt, TextAlign,
};

use super::*;
use crate::engine_host::office_host::{OfficeState as HostState, Rect};

const DPI: u16 = 192;
const A4: PageSize = PageSize {
    w_pt: 595.0,
    h_pt: 842.0,
};

#[derive(Default)]
struct Log {
    events: Vec<HostEvent>,
    answers: Vec<HostEdit>,
    /// (id, page, region)
    asked: Vec<(u64, u32, Option<Rect>)>,
    cancels: Vec<u64>,
    stats: usize,
    next: u64,
}

#[derive(Clone, Default)]
struct Helper(Arc<Mutex<Log>>);

impl Helper {
    fn log(&self) -> MutexGuard<'_, Log> {
        self.0.lock().unwrap()
    }

    fn deliver(&self, id: u64, rect: Option<Rect>) {
        let (w, h) = rect.map_or((8, 8), |r| (r.w.min(8), r.h.min(8)));
        self.log().events.push(HostEvent::Picture {
            id,
            w,
            h,
            rgba: vec![7; (w * h * 4) as usize],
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

fn fallback() -> OfficePicture {
    OfficePicture::Page {
        page: 0,
        zoom_pct: 100,
        dpi: DPI,
    }
}

/// What the window's build asks for one page: every tile (A4 at 2x DPI, 96 pt to the inch: 4 × 5) and the page held under them.
/// How many came back with pixels.
fn build(view: &OfficeView) -> usize {
    let mut shown = usize::from(view.picture(fallback()).is_some());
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
    view.poll();
    (helper, view)
}

/// Answer every ask the helper has not answered since `from`, one poll each: the window is asked to draw at each.
fn answer_from(helper: &Helper, view: &mut OfficeView, from: usize) {
    let asked: Vec<_> = helper.log().asked[from..].to_vec();
    for (id, _, region) in asked {
        helper.deliver(id, region);
        assert!(view.poll().is_some(), "a tile that arrives is drawn in its own turn");
    }
}

#[test]
fn fifty_keys_redraw_only_the_dirty_tiles_and_never_blank_the_page() {
    let (helper, mut view) = open();
    assert!(kinds::uses_tiles(100, DPI));
    assert_eq!(build(&view), 0, "nothing is held before the first answers");
    assert_eq!(helper.log().asked.len(), 21, "20 tiles and the page held under them");
    answer_from(&helper, &mut view, 0);
    assert_eq!(build(&view), 21);

    // The strip's tiles: columns 0 and 1 of row 0 (x 20..270 pt is 53..720 px at scale 2.667; y 20..38 pt is 53..101 px).
    let dirty_regions = |region: &Option<Rect>| match region {
        None => true,
        Some(r) => r.y == 0 && (r.x == 0 || r.x == 512),
    };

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
        let log = helper.log();
        let new = &log.asked[before..];
        assert_eq!(
            new.len(),
            3,
            "key {key}: two dirty tiles and the page held, nothing else"
        );
        assert!(
            new.iter().all(|(_, _, region)| dirty_regions(region)),
            "a tile outside the strip was asked"
        );
        drop(log);
        answer_from(&helper, &mut view, before);
        assert_eq!(build(&view), 21);
        assert_eq!(
            helper.log().asked.len(),
            before + 3,
            "an answered tile is not asked again"
        );
    }
    assert_eq!(view.samples.len(), 50, "one key-to-pixels time per key");
    assert_eq!(helper.log().stats, opened, "no stats per key");
    std::thread::sleep(STATS_PAUSE + Duration::from_millis(80));
    view.poll();
    view.poll();
    assert_eq!(helper.log().stats, opened + 1, "one stats request after the pause");
}

#[test]
fn an_edit_ends_the_asks_it_hits_and_leaves_the_others_running() {
    let (helper, mut view) = open();
    build(&view);
    // Everything is on its way: the key's strip hits two tiles and the page held.
    assert!(view.edit(EditOp::InsertText("x".into())));
    let (mut hit, mut left) = (Vec::<u64>::new(), Vec::<u64>::new());
    for (id, _, region) in helper.log().asked.iter() {
        if region.is_none_or(|r| r.y == 0 && (r.x == 0 || r.x == 512)) {
            hit.push(*id);
        } else {
            left.push(*id);
        }
    }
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
    build(&view);
    answer_from(&helper, &mut view, 0);
    let before = helper.log().asked.len();
    assert!(view.edit(EditOp::InsertText("x".into())));
    helper
        .log()
        .answers
        .push(HostEdit::Edited(Box::new(edited(1, Dirty::All))));
    assert!(view.poll().is_some());
    assert_eq!(build(&view), 21, "nothing blank");
    assert_eq!(helper.log().asked.len() - before, 21, "all of it is asked again");
}

// ---------------------------------------------------------------------------------------------------------------
// The stderr line (mac-264): 30 keys at 100 % and at the page-fit 146 %, and a dropped picture answer.
// ---------------------------------------------------------------------------------------------------------------

/// What the window of 1512x982 points at DPI 192 asks at `zoom`: the page held under the tiles, and the tiles of the
/// columns and rows it shows (the page at 146 % is 5 columns of tiles wide; the window shows its first 4 rows).
fn wants(view: &OfficeView, zoom: u16) -> usize {
    let (cols, rows) = if zoom == 100 { (4, 5) } else { (5, 4) };
    let page = OfficePicture::Page {
        page: 0,
        zoom_pct: zoom,
        dpi: DPI,
    };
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
