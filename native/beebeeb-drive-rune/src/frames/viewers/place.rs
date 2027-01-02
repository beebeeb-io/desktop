//! Where the person is in an open file, to go back to when the same file comes on screen again (a lock, a restart
//! of the helper, Settings in front). Numbers only, in the window's memory: nothing of the file's content, nothing on the
//! disk, nothing in a log. A sign-out and a close by the person drop it.

use std::cell::Cell as Kept;

use beebeeb_office_protocol::office::{EditOp, HitMode, PageRect};

use super::source::Body;
use super::{Editor, Ui};
use crate::frames::office::docs::{FIT_MAX, ZOOM_MIN};
use crate::frames::office::edit::{EditUi, sheet, slide, word};
use crate::frames::office::sheets::{Cell, SheetView};

/// The height of one line of a text, in the reader and in the editor (`text.rs`, `editor_minimap.rs`).
pub(super) const TEXT_LINE_H: f32 = 21.0;

thread_local! {
    /// The line at the top of the reader's text as it was last scrolled (`note_read_scroll`), on this thread.
    static READ_LINE: Kept<usize> = const { Kept::new(0) };
}

/// The text reader's scroll offset was reported: the line at its top is kept.
pub(super) fn note_read_scroll(at: rune::ScrollPos) {
    let line = (at.offset[1] / TEXT_LINE_H).round().max(0.0) as usize;
    READ_LINE.with(|cell| cell.set(line));
}

/// The line at the top of the reader last noted.
fn read_first_line() -> usize {
    READ_LINE.with(Kept::get)
}

/// A new file or a new version: its reader starts at the top.
pub(super) fn forget_read_scroll() {
    READ_LINE.with(|cell| cell.set(0));
}

#[cfg(test)]
pub(super) fn set_read_scroll_for_test(line: usize) {
    READ_LINE.with(|cell| cell.set(line));
}

/// The line at the top of the editor as last scrolled (`editor_minimap`).
pub(super) fn editor_first_line() -> usize {
    (super::editor_minimap::current_scroll() / TEXT_LINE_H)
        .round()
        .max(0.0) as usize
}

#[cfg(test)]
pub(super) fn set_editor_scroll_for_test(line: usize) {
    super::editor_minimap::set_scroll_for_test(line as f32 * TEXT_LINE_H);
}

/// The line at the top of the text or note on screen, in its reader or (`editing`) in its editor; `None`: no text.
pub(super) fn text_first_line(body: &Body, editing: bool) -> Option<usize> {
    let text = matches!(body, Body::Text(_) | Body::Markdown(_));
    text.then(|| if editing { editor_first_line() } else { read_first_line() })
}

/// The place in a text or note, to put back once it is on screen: numbers only, lines and columns from 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TextAt {
    pub editing: bool,
    pub caret_line: usize,
    pub caret_column: usize,
    pub first_line: usize,
}

/// The person's place in one open document.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Place {
    /// `into`: how far into the page the stage stands, as a share of the page's height. `caret`: its page (from 0) and a
    /// point of that page.
    Doc {
        page: u32,
        into: f32,
        zoom: u16,
        fit: bool,
        outline_open: bool,
        caret: Option<(u32, f32, f32)>,
    },
    Sheet {
        sheet: u32,
        current: Cell,
        selection: Option<(Cell, Cell)>,
        top_left: Cell,
    },
    Deck { current: u32, zoom: u16 },
    /// A text or note, in the reader or in the editor. `editing`: the editor was open. `caret_line` and `caret_column`
    /// (characters from the line's start) count only then. `first_line`: the line at the top, counted in rows of
    /// [`TEXT_LINE_H`] down the scroller: a long line that wraps, and a rendered note, take more of them than the text
    /// has lines.
    Text {
        editing: bool,
        caret_line: usize,
        caret_column: usize,
        first_line: usize,
    },
}

/// What the editor's helper is still to be told of the place on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Back {
    /// The cells the window shows as selected.
    Cells,
    /// Put the caret at this point of this page (from 0).
    Caret(u32, f32, f32),
}

/// A document the person can be somewhere in is on screen.
pub(super) fn is_live(body: &Body) -> bool {
    matches!(
        body,
        Body::Doc(_) | Body::Sheet(_) | Body::Deck(_) | Body::Text(_) | Body::Markdown(_)
    )
}

/// The caret's page and a point of that page on its line: its left edge, the middle of its height.
fn caret_point(caret: &PageRect) -> (u32, f32, f32) {
    (caret.page, caret.rect.x, caret.rect.y + caret.rect.h / 2.0)
}

/// `cell`, never past the sheet's last row and column.
fn inside(view: &SheetView, cell: Cell) -> Cell {
    Cell {
        row: cell.row.min(view.extent.0.saturating_sub(1)),
        col: cell.col.min(view.extent.1.saturating_sub(1)),
    }
}

/// Where the person is in a text or note on screen; `editor`: the text editor, when it is open. Lines and columns from
/// 0; a word of the text is never in it.
pub(super) fn text_place(body: &Body, editor: Option<&Editor>) -> Option<Place> {
    if !matches!(body, Body::Text(_) | Body::Markdown(_)) {
        return None;
    }
    let Some(editor) = editor else {
        return Some(Place::Text {
            editing: false,
            caret_line: 0,
            caret_column: 0,
            first_line: read_first_line(),
        });
    };
    let text = &editor.edit.text;
    let mut at = editor.edit.focus.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let caret_column = text[..at]
        .rsplit('\n')
        .next()
        .map_or(0, |line| line.chars().count());
    Some(Place::Text {
        editing: true,
        caret_line: editor.caret_line(),
        caret_column,
        first_line: editor_first_line(),
    })
}

impl Place {
    /// Where the person is in `body`; `None`: it is no open document.
    pub(super) fn of(body: &Body, edit: Option<&EditUi>) -> Option<Place> {
        match body {
            Body::Doc(doc) => {
                let (page, into) = doc.stands();
                Some(Place::Doc {
                    page,
                    into,
                    zoom: doc.view.zoom,
                    fit: doc.fit,
                    outline_open: doc.outline_open,
                    caret: edit.and_then(|edit| edit.caret.as_ref()).map(caret_point),
                })
            }
            Body::Sheet(view) => Some(Place::Sheet {
                sheet: view.sheet,
                current: view.current,
                selection: view.selection,
                top_left: view.top_left,
            }),
            Body::Deck(deck) => Some(Place::Deck {
                current: deck.view.current,
                zoom: deck.view.zoom,
            }),
            _ => None,
        }
    }

    /// `body` shows this place. `false`: it is of another kind or shows another sheet, and nothing changed.
    pub(super) fn put(&self, body: &mut Body) -> bool {
        match (self, body) {
            (
                Place::Doc {
                    page,
                    into,
                    zoom,
                    fit,
                    outline_open,
                    ..
                },
                Body::Doc(doc),
            ) => {
                doc.view.zoom = (*zoom).clamp(ZOOM_MIN, FIT_MAX);
                doc.fit = *fit;
                doc.outline_open = *outline_open;
                doc.go_back_to((*page, *into));
                true
            }
            (
                Place::Sheet {
                    sheet,
                    current,
                    selection,
                    top_left,
                },
                Body::Sheet(view),
            ) if *sheet == view.sheet => {
                view.current = inside(view, *current);
                view.selection = selection.map(|(a, b)| (inside(view, a), inside(view, b)));
                view.top_left = inside(view, *top_left);
                // The words were the old cell's: the formula bar shows the cell's own.
                view.formula.clear();
                true
            }
            (Place::Deck { current, zoom }, Body::Deck(deck)) => {
                deck.view.zoom = *zoom;
                deck.go(*current);
                true
            }
            // Lines and the caret of a text are put back once its reader or editor is on screen (`text_draft.rs`).
            (Place::Text { .. }, Body::Text(_) | Body::Markdown(_)) => true,
            _ => false,
        }
    }

    /// The place in a text or note, as the window puts it back; `None`: not a text's place.
    pub(super) fn text_at(&self) -> Option<TextAt> {
        match self {
            Place::Text {
                editing,
                caret_line,
                caret_column,
                first_line,
            } => Some(TextAt {
                editing: *editing,
                caret_line: *caret_line,
                caret_column: *caret_column,
                first_line: *first_line,
            }),
            _ => None,
        }
    }
}

impl Back {
    /// What a helper that started again is to be told of `body`; `None`: nothing.
    pub(crate) fn of(body: &Body, caret: Option<&PageRect>) -> Option<Back> {
        match body {
            Body::Sheet(_) => Some(Back::Cells),
            Body::Doc(_) => caret.map(caret_point).map(|(page, x, y)| Back::Caret(page, x, y)),
            _ => None,
        }
    }
}

/// Tell the editor's helper the place on screen, once it takes calls. Neither call changes the document, so both also
/// pass while a kept draft is offered. Not taken: it stays for the next poll.
pub(crate) fn tell(ui: &mut Ui) {
    let (Some(back), Some(edit)) = (ui.office.back, ui.office.edit.as_ref()) else {
        return;
    };
    if edit.stopped {
        ui.office.back = None;
        return;
    }
    // The person went on in the meantime: the caret stays where they put it.
    let went_on = edit.caret.is_some();
    if !ui.source.can_edit(&ui.file.id) {
        return;
    }
    let told = match (back, &ui.file.body) {
        (Back::Cells, Body::Sheet(view)) => ui.source.edit(
            &ui.file.id,
            EditOp::SelectCells {
                sheet: view.sheet,
                range: sheet::range_of(view),
            },
        ),
        (Back::Caret(page, x, y), Body::Doc(_)) => {
            went_on || ui.source.hit(&ui.file.id, page, x, y, HitMode::Place)
        }
        _ => false,
    };
    if told {
        ui.office.back = None;
    }
}

impl Ui {
    /// What has the keyboard in the open document's editor.
    pub(super) fn surface_key(&self) -> &'static str {
        match self.file.body {
            Body::Sheet(_) => sheet::focus_key(&self.office.grid),
            Body::Deck(_) => slide::FOCUS_KEY,
            _ => word::SURFACE,
        }
    }

    /// Where the person is in the document on screen: an Office document, or a text or note.
    pub(super) fn place_here(&self) -> Option<Place> {
        Place::of(&self.file.body, self.office.edit.as_ref())
            .or_else(|| text_place(&self.file.body, self.editor.as_ref()))
    }

    /// Where the person is in the document on screen, or was in the one that is away.
    pub(super) fn place_now(&mut self) -> Option<Place> {
        self.place_here().or_else(|| self.place.take())
    }

    /// The document is on screen again: it goes to where the person was. `again`: it was away (a lock, a restart).
    pub(super) fn put_back(&mut self, place: Place, again: bool) {
        if let (Place::Sheet { sheet, top_left, .. }, Body::Sheet(view)) = (&place, &self.file.body)
            && *sheet != view.sheet
            && (*sheet as usize) < view.tabs.len() + view.more.unnamed as usize
        {
            // The source shows that sheet from here on, and its next body is that sheet's.
            self.source
                .office_cells(&self.file.id, *sheet, top_left.row, top_left.col, 1, 1);
            if let Some(body) = self.source.poll(&self.file.id) {
                self.file.body.wipe();
                self.file.body = body;
            }
        }
        if !place.put(&mut self.file.body) {
            // A sheet that is gone: the workbook stands as it opened. Stopped meanwhile: kept for the next time.
            if !is_live(&self.file.body) {
                self.place = Some(place);
            }
            return;
        }
        // A text's reader or editor is put at its lines once it is on screen (`text_draft.rs`), the editor possibly
        // opening on its draft first.
        if let Some(at) = place.text_at() {
            self.text_restore = Some(at);
            self.stand = false;
            return;
        }
        self.stand = true;
        if again {
            self.office.back = match place {
                Place::Sheet { .. } => Some(Back::Cells),
                Place::Doc { caret, .. } => caret.map(|(page, x, y)| Back::Caret(page, x, y)),
                Place::Deck { .. } | Place::Text { .. } => None,
            };
            if self.source.can_edit(&self.file.id) {
                self.focus = Some(self.surface_key());
            }
        }
    }
}
