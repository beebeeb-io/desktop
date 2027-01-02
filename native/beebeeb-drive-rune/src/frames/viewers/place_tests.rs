//! Tests of the place in an open Office file ([`super::place`]): a source of the test's own gives out bodies in order and
//! notes what it is asked. Every name is invented.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use beebeeb_office_protocol::office::{CellRange, EditKind, EditOp, HitMode, PageRect, RectPt};
use rune::{Env, Runtime};

use super::place::{self, Back, Place};
use super::source::{Body, Details, EditAnswer, OpenError, OpenFile, TextDoc, ViewerSource, plain_lines};
use super::{EDITOR_KEY, Ui, close, end_session, office_over, open_from, poll, sync, wire};
use crate::frames::office::docs::live_tests::doc_of;
use crate::frames::office::edit::EditUi;
use crate::frames::office::sheets::{Cell, SheetView, sheets_fixture};
use crate::frames::office::states::{OfficeState, StateBody};
use crate::shell::app::{Event, GateState};
use crate::shell::host;
use crate::{State, init, view};

const FILE: &str = "f-invented-place";

/// What the source gives out and what it was asked, shared with the test.
#[derive(Default)]
struct Script {
    bodies: VecDeque<Body>,
    answers: VecDeque<EditAnswer>,
    /// The sheet of the last workbook given out.
    sheet: u32,
    /// The sheets whose cells were asked.
    cells: Vec<u32>,
    ops: Vec<EditOp>,
    hits: Vec<(u32, f32, f32, HitMode)>,
    can_edit: bool,
}

struct Stage(Rc<RefCell<Script>>);

fn file() -> OpenFile {
    OpenFile {
        id: FILE.into(),
        path: vec!["Files".into()],
        name: "Invented".into(),
        facts: String::new(),
        version: 1,
        body: Body::Decrypting { done: 0, total: 1 },
        details: Details::default(),
        newer: None,
    }
}

impl ViewerSource for Stage {
    fn open(&mut self, id: &str) -> Result<OpenFile, OpenError> {
        Ok(OpenFile { id: id.into(), ..file() })
    }
    fn poll(&mut self, _: &str) -> Option<Body> {
        let mut script = self.0.borrow_mut();
        let body = script.bodies.pop_front()?;
        if let Body::Sheet(view) = &body {
            script.sheet = view.sheet;
        }
        Some(body)
    }
    fn cancel(&mut self, _: &str) {}
    fn retry(&mut self, id: &str) -> Result<OpenFile, OpenError> {
        self.open(id)
    }
    fn office_live(&self) -> bool {
        true
    }
    fn can_edit(&self, _: &str) -> bool {
        self.0.borrow().can_edit
    }
    fn edit(&mut self, _: &str, op: EditOp) -> bool {
        self.0.borrow_mut().ops.push(op);
        true
    }
    fn hit(&mut self, _: &str, page: u32, x: f32, y: f32, mode: HitMode) -> bool {
        self.0.borrow_mut().hits.push((page, x, y, mode));
        true
    }
    fn poll_edit(&mut self, _: &str) -> Option<EditAnswer> {
        self.0.borrow_mut().answers.pop_front()
    }
    fn office_cells(&self, _: &str, sheet: u32, _: u32, _: u32, _: u32, _: u32) {
        let mut script = self.0.borrow_mut();
        script.cells.push(sheet);
        if script.sheet != sheet {
            script.sheet = sheet;
            script.bodies.push_front(book(sheet));
        }
    }
}

/// Sheet `sheet` of a workbook of three, 400 rows by 30 columns, as it opens: at A1.
fn book(sheet: u32) -> Body {
    let mut view = sheets_fixture::board();
    view.cells.clear();
    view.col_widths = vec![80.0; 30];
    view.row_heights = vec![24.0; 400];
    view.extent = (400, 30);
    view.sheet = sheet;
    view.active = sheet as usize;
    view.selection = None;
    view.current = Cell { row: 0, col: 0 };
    view.top_left = Cell { row: 0, col: 0 };
    view.formula = String::new();
    Body::Sheet(view)
}

fn opening() -> Body {
    Body::OfficeState(StateBody::new(OfficeState::Opening, false))
}

const CURRENT: Cell = Cell { row: 211, col: 5 };
const RANGE: (Cell, Cell) = (CURRENT, Cell { row: 219, col: 6 });
const TOP_LEFT: Cell = Cell { row: 200, col: 3 };

fn place_on_sheet_two() -> Place {
    Place::Sheet {
        sheet: 2,
        current: CURRENT,
        selection: Some(RANGE),
        top_left: TOP_LEFT,
    }
}

fn sheet(ui: &Ui) -> &SheetView {
    match &ui.file.body {
        Body::Sheet(view) => view,
        other => panic!("not a sheet: {other:?}"),
    }
}

/// The person goes to sheet 2, F212 to G220, scrolled. The source shows that sheet too.
fn go_to_sheet_two(ui: &mut Ui, script: &Rc<RefCell<Script>>) {
    script.borrow_mut().bodies.push_back(book(2));
    // The person's own press: the view is on the sheet before its cells come.
    if let Body::Sheet(view) = &mut ui.file.body {
        (view.sheet, view.active) = (2, 2);
    }
    assert!(ui.pump());
    let Body::Sheet(view) = &mut ui.file.body else {
        panic!("not a sheet")
    };
    (view.current, view.selection, view.top_left) = (CURRENT, Some(RANGE), TOP_LEFT);
    script.borrow_mut().cells.clear();
}

fn is_on_sheet_two(ui: &Ui) {
    let view = sheet(ui);
    assert_eq!(
        (view.sheet, view.current, view.selection, view.top_left),
        (2, CURRENT, Some(RANGE), TOP_LEFT)
    );
}

fn is_at_the_beginning(ui: &Ui) {
    let view = sheet(ui);
    let start = Cell { row: 0, col: 0 };
    assert_eq!((view.sheet, view.current, view.selection, view.top_left), (0, start, None, start));
}

fn script() -> Rc<RefCell<Script>> {
    Rc::new(RefCell::new(Script {
        can_edit: true,
        ..Script::default()
    }))
}

fn runtime(state: State) -> Runtime<State> {
    let env = Env {
        system_dark: false,
        scale: 1.0,
    };
    Runtime::new(state, view, (1278.0, 798.0), env)
}

/// A window with the file open on `body`.
fn window(body: Body) -> (Runtime<State>, Rc<RefCell<Script>>) {
    let script = script();
    let mut state = init();
    assert!(open_from(&mut state, Box::new(Stage(script.clone())), FILE));
    script.borrow_mut().bodies.push_back(body);
    assert!(ui(&mut state).pump());
    (runtime(state), script)
}

fn ui(s: &mut State) -> &mut Ui {
    super::ui(s).expect("a file is open")
}

/// A window whose route's file comes from the script, open on the first sheet of the workbook.
fn routed() -> (Runtime<State>, Rc<RefCell<Script>>) {
    let script = script();
    let mut state = init();
    let for_source = script.clone();
    wire(&mut state, Box::new(move || Box::new(Stage(for_source.clone()))));
    let mut rt = runtime(state);
    rt.update(|s, _| {
        host::dispatch(s, Event::OpenItem(FILE.to_string()));
    });
    read(&mut rt, &script);
    (rt, script)
}

/// The route's file is opened and its workbook read, on the first sheet.
fn read(rt: &mut Runtime<State>, script: &Rc<RefCell<Script>>) {
    script.borrow_mut().bodies = VecDeque::from([book(0)]);
    rt.update(|s, tx| {
        assert!(poll(s, tx), "opened");
        assert!(poll(s, tx), "read");
    });
}

#[test]
fn a_workbook_comes_back_on_its_sheet_and_its_cell() {
    let (mut rt, script) = window(book(0));
    rt.update(|s, tx| {
        let ui = ui(s);
        go_to_sheet_two(ui, &script);
        script.borrow_mut().bodies.extend([opening(), book(0)]);
        assert!(ui.pump());
        assert!(ui.place.is_some(), "kept while the workbook is away");
        assert!(ui.pump());
        is_on_sheet_two(ui);
        assert_eq!(script.borrow().cells.first(), Some(&2), "the source is asked for that sheet first");
        assert!(ui.stand && ui.place.is_none());
        office_over::poll(s, tx);
        office_over::poll(s, tx);
    });
    let told = EditOp::SelectCells {
        sheet: 2,
        range: CellRange {
            row: 211,
            col: 5,
            rows: 9,
            cols: 2,
        },
    };
    assert!(script.borrow().ops == vec![told], "the helper is told the cells, once");
}

#[test]
fn a_late_body_of_the_other_sheet_does_not_take_the_window_back() {
    let (mut rt, script) = window(book(0));
    rt.update(|s, _| {
        let ui = ui(s);
        go_to_sheet_two(ui, &script);
        script.borrow_mut().bodies.push_back(book(0));
        assert!(ui.pump());
        is_on_sheet_two(ui);
        assert!(ui.office.back.is_none(), "it was never away: the helper knows its cells");
    });
}

#[test]
fn a_sheet_that_is_gone_opens_as_the_workbook_opened() {
    let (mut rt, script) = window(book(0));
    rt.update(|s, _| {
        let ui = ui(s);
        go_to_sheet_two(ui, &script);
        let mut shorter = book(0);
        if let Body::Sheet(view) = &mut shorter {
            view.tabs.truncate(1);
        }
        script.borrow_mut().bodies.extend([opening(), shorter]);
        assert!(ui.pump() && ui.pump());
        is_at_the_beginning(ui);
        assert!(ui.place.is_none() && ui.office.back.is_none());
        assert!(script.borrow().cells.is_empty(), "nothing is asked of a sheet that is not there");
    });
}

#[test]
fn a_document_goes_back_to_its_page_its_zoom_and_its_caret() {
    let caret = PageRect {
        page: 4,
        rect: RectPt {
            x: 100.0,
            y: 200.0,
            w: 1.0,
            h: 12.0,
        },
    };
    let (mut rt, script) = window(doc_of(60, 100, 1));
    rt.update(|s, tx| {
        let open = ui(s);
        let Body::Doc(doc) = &mut open.file.body else {
            panic!("not a document")
        };
        (doc.view.zoom, doc.outline_open) = (150, false);
        doc.go_to_page(5);
        doc.scroll_y += 300.0;
        let (scroll_y, stood) = (doc.scroll_y, doc.stands());
        assert!(stood.0 == 5 && stood.1 > 0.0);
        let mut edit = EditUi::new(EditKind::Docx);
        edit.caret = Some(caret);
        open.office.edit = Some(edit);

        script.borrow_mut().bodies.extend([opening(), doc_of(60, 100, 1)]);
        script.borrow_mut().answers.push_back(EditAnswer::Restored {
            at: "14:32".into(),
            content: Some(0),
        });
        assert!(open.pump() && open.pump());
        let Body::Doc(doc) = &open.file.body else {
            panic!("not a document")
        };
        assert_eq!((doc.page, doc.view.zoom, doc.fit, doc.outline_open), (5, 150, false, false));
        assert_eq!(doc.restore, Some(stood));
        assert!((doc.scroll_y - scroll_y).abs() < 0.6, "{} for {scroll_y}", doc.scroll_y);
        office_over::poll(s, tx);
        office_over::poll(s, tx);
        assert_eq!(script.borrow().hits, vec![(4, 100.0, 206.0, HitMode::Place)], "once, on the caret's line");

        // The person put the caret somewhere before the helper could be told: it stays there.
        let open = ui(s);
        open.office.back = Some(Back::Caret(4, 100.0, 206.0));
        open.office.edit.as_mut().expect("the editor").caret = Some(caret);
        office_over::poll(s, tx);
        assert_eq!(script.borrow().hits.len(), 1);
        assert!(ui(s).office.back.is_none());
    });
}

#[test]
fn a_lock_keeps_the_place_and_a_sign_out_drops_it() {
    let (mut rt, script) = routed();
    let lock = |s: &mut State| {
        go_to_sheet_two(ui(s), &script);
        host::dispatch(s, Event::Gate(GateState::Locked));
        sync(s);
        assert!(s.viewer.ui.is_none(), "no file is open under the lock");
        assert_eq!(s.viewer.place, Some((FILE.to_string(), place_on_sheet_two())));
    };
    rt.update(|s, _| {
        lock(s);
        host::dispatch(s, Event::Gate(GateState::Ready));
    });
    read(&mut rt, &script);
    rt.update(|s, _| {
        is_on_sheet_two(ui(s));
        assert!(s.viewer.place.is_none());
        lock(s);
        end_session(s, true);
        assert!(s.viewer.place.is_none(), "it goes with the account");
        host::dispatch(s, Event::Gate(GateState::Ready));
    });
    read(&mut rt, &script);
    rt.update(|s, _| is_at_the_beginning(ui(s)));
}

#[test]
fn who_closes_the_file_leaves_no_place() {
    let (mut rt, script) = routed();
    // By the page's own close, and by a route that leaves the file.
    for by_route in [false, true] {
        rt.update(|s, _| {
            go_to_sheet_two(ui(s), &script);
            if by_route {
                host::dispatch(s, Event::Escape);
                sync(s);
            } else {
                close(s);
            }
            assert!(s.viewer.ui.is_none() && s.viewer.place.is_none());
            host::dispatch(s, Event::OpenItem(FILE.to_string()));
        });
        read(&mut rt, &script);
        rt.update(|s, _| is_at_the_beginning(ui(s)));
    }
}

#[test]
fn the_place_is_for_its_own_file_only() {
    let (mut rt, script) = routed();
    rt.update(|s, _| {
        close(s);
        s.viewer.place = Some(("f-invented-other".to_string(), place_on_sheet_two()));
        host::dispatch(s, Event::OpenItem(FILE.to_string()));
    });
    read(&mut rt, &script);
    rt.update(|s, _| {
        is_at_the_beginning(ui(s));
        assert!(s.viewer.place.is_none());
    });
}

/// `lines` as a plain text file holds them, one paragraph per line.
fn text_body(lines: &[&str]) -> Body {
    Body::Text(TextDoc {
        lines: plain_lines(&lines.join("\n")),
        truncated: None,
    })
}

/// `count` lines, "line 0" to "line {count - 1}".
fn numbered(count: usize) -> Vec<String> {
    (0..count).map(|i| format!("line {i}")).collect()
}

fn as_lines(lines: &[String]) -> Vec<&str> {
    lines.iter().map(String::as_str).collect()
}

/// The character column of the editor's caret on its line.
fn caret_col(editor: &super::Editor) -> usize {
    let text = &editor.edit.text;
    let at = editor.edit.focus.min(text.len());
    text[..at].rsplit('\n').next().map_or(0, |line| line.chars().count())
}

/// A window whose route's file comes from the script, open on the text `lines`.
fn text_routed(lines: &[&str]) -> (Runtime<State>, Rc<RefCell<Script>>) {
    let script = script();
    let mut state = init();
    let for_source = script.clone();
    wire(&mut state, Box::new(move || Box::new(Stage(for_source.clone()))));
    let mut rt = runtime(state);
    rt.update(|s, _| {
        host::dispatch(s, Event::OpenItem(FILE.to_string()));
    });
    read_text(&mut rt, &script, lines);
    (rt, script)
}

fn read_text(rt: &mut Runtime<State>, script: &Rc<RefCell<Script>>, lines: &[&str]) {
    script.borrow_mut().bodies = VecDeque::from([text_body(lines)]);
    rt.update(|s, tx| {
        assert!(poll(s, tx), "opened");
        assert!(poll(s, tx), "read");
    });
}

#[test]
fn a_text_comes_back_in_its_editor_at_its_caret_and_its_line() {
    let owned = numbered(20);
    let (mut rt, _) = window(text_body(&as_lines(&owned)));
    rt.update(|s, _| {
        let ui = ui(s);
        ui.edit();
        let editor = ui.editor.as_mut().expect("the editor");
        // Line 4 ("line 4"), character 2.
        let byte = editor.edit.text.find("line 4").expect("line 4") + 2;
        editor.edit.set_caret(byte);
        place::set_editor_scroll_for_test(5);
        let here = ui.place_here().expect("a place in the text");
        assert_eq!(
            here,
            Place::Text {
                editing: true,
                caret_line: 4,
                caret_column: 2,
                first_line: 5,
            }
        );
        assert!(!format!("{here:?}").contains("line 4"), "numbers only, no word of the text");
        assert_eq!(ui.place_now(), Some(here.clone()));

        // Away (the window closed, the editor with it) and back on the same text.
        ui.editor = None;
        ui.put_back(here, true);
        assert!(ui.draft_poll(true), "the editor is back");
        let editor = ui.editor.as_ref().expect("the editor");
        assert_eq!(editor.caret_line(), 4);
        assert_eq!(caret_col(editor), 2);
        assert_eq!(ui.text_top, Some(5), "the line at the top");
        assert_eq!(ui.focus, Some(EDITOR_KEY));
        assert!(ui.text_restore.is_none());
    });
}

#[test]
fn a_text_reader_comes_back_at_its_line() {
    let owned = numbered(30);
    let (mut rt, _) = window(text_body(&as_lines(&owned)));
    rt.update(|s, _| {
        let ui = ui(s);
        place::set_read_scroll_for_test(8);
        let here = ui.place_here().expect("a place in the text");
        assert_eq!(
            here,
            Place::Text {
                editing: false,
                caret_line: 0,
                caret_column: 0,
                first_line: 8,
            }
        );
        ui.put_back(here, true);
        assert!(ui.draft_poll(true));
        assert!(ui.editor.is_none(), "the reader stays the reader");
        assert_eq!(ui.text_top, Some(8));
    });
}

#[test]
fn a_text_that_is_shorter_now_comes_back_with_its_caret_in_the_last_line() {
    let (mut rt, _) = window(text_body(&["one", "two", "three"]));
    rt.update(|s, _| {
        let ui = ui(s);
        ui.put_back(
            Place::Text {
                editing: true,
                caret_line: 40,
                caret_column: 9,
                first_line: 30,
            },
            true,
        );
        assert!(ui.draft_poll(true));
        let editor = ui.editor.as_ref().expect("the editor");
        // "one\ntwo\nthree\n": the last line (3) is the empty one after the final break, its column 0.
        assert_eq!(editor.caret_line(), 3);
        assert_eq!(caret_col(editor), 0);
        // The rows of a wrapped line count too, so this is no line of the text: the scroller stops at its end.
        assert_eq!(ui.text_top, Some(30));
    });
}

#[test]
fn a_lock_of_the_screen_keeps_the_line_of_a_reader_and_of_an_editor() {
    let owned = numbered(30);
    let (mut rt, _) = window(text_body(&as_lines(&owned)));
    rt.update(|s, _| {
        let ui = ui(s);
        place::set_read_scroll_for_test(12);
        place::set_editor_scroll_for_test(7);
        ui.keep_for_later();
        assert_eq!(ui.text_top, Some(12), "the reader's line");
        assert!(!ui.caret_to_show);
        ui.edit();
        ui.keep_for_later();
        assert_eq!(ui.text_top, Some(7), "the editor's line");
        assert!(ui.caret_to_show);
    });
}

#[test]
fn a_lock_keeps_the_place_in_a_text_and_a_sign_out_drops_it() {
    let owned = numbered(20);
    let lines = as_lines(&owned);
    let (mut rt, _script) = text_routed(&lines);
    rt.update(|s, _| {
        place::set_read_scroll_for_test(6);
        let here = ui(s).place_here().expect("a place in the text");
        assert_eq!(
            here,
            Place::Text {
                editing: false,
                caret_line: 0,
                caret_column: 0,
                first_line: 6,
            }
        );
        host::dispatch(s, Event::Gate(GateState::Locked));
        sync(s);
        assert!(s.viewer.ui.is_none(), "no file is open under the lock");
        assert_eq!(s.viewer.place, Some((FILE.to_string(), here)));
        end_session(s, true);
        assert!(s.viewer.place.is_none(), "it goes with the account");
        host::dispatch(s, Event::Gate(GateState::Ready));
    });
    read_text(&mut rt, &_script, &lines);
    rt.update(|s, _| {
        let ui = ui(s);
        assert!(ui.place.is_none());
        assert_eq!(
            ui.place_here(),
            Some(Place::Text {
                editing: false,
                caret_line: 0,
                caret_column: 0,
                first_line: 0,
            }),
            "starts over at its beginning"
        );
        assert!(ui.editor.is_none());
    });
}
