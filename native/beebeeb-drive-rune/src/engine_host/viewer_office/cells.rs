//! The cells of an open sheet: which block to ask, and how a block's answer merges into the sheet. Child of
//! `viewer_office.rs`.

use super::*;

/// An edited sheet goes on past its last filled cell, so there is always a row below and a column beside it to type in.
const ROOM_ROWS: u32 = 100;
const ROOM_COLS: u32 = 10;
/// What a small or a new sheet has at least.
const LEAST_ROWS: u32 = 200;
const LEAST_COLS: u32 = 26;

/// The rows and columns the grid of an edited sheet has, for one whose filled cells take `size`.
fn with_room(size: (u32, u32)) -> (u32, u32) {
    (
        size.0.saturating_add(ROOM_ROWS).clamp(LEAST_ROWS, check::MAX_SHEET_ROWS),
        size.1.saturating_add(ROOM_COLS).clamp(LEAST_COLS, check::MAX_SHEET_COLS),
    )
}

/// A block the host took and has not answered yet. A range too large for one frame is answered in parts, so `left`
/// counts the cells still to come; `stale`: an edit was sent after it was asked, so its answer is older than the edit.
pub(super) struct Inflight {
    sheet: u32,
    range: CellRange,
    left: u64,
    stale: bool,
}

/// What the sheets are called. The helper names them once, at the open; an edit's answer says what changed, never a
/// name, so a new name is kept here, with the content id it holds from: an undo goes back to an earlier id.
#[derive(Default)]
pub(super) struct Names {
    now: Vec<String>,
    from: Vec<(u64, Vec<String>)>,
    /// The newest content id answered.
    newest: u64,
    /// New names sent and not answered: the request, the sheet and its name.
    asked: Vec<(u64, u32, String)>,
}

/// A sheet's name is the document's: overwritten when it goes.
impl Drop for Names {
    fn drop(&mut self) {
        self.now.iter_mut().for_each(Zeroize::zeroize);
        self.from.iter_mut().flat_map(|(_, names)| names).for_each(Zeroize::zeroize);
        self.asked.iter_mut().for_each(|(_, _, name)| name.zeroize());
    }
}

/// The two blocks share a cell.
fn touches(a: &CellRange, b: &CellRange) -> bool {
    let end = |start: u32, len: u32| u64::from(start) + u64::from(len);
    a.rows > 0
        && a.cols > 0
        && b.rows > 0
        && b.cols > 0
        && u64::from(a.row) < end(b.row, b.rows)
        && u64::from(b.row) < end(a.row, a.rows)
        && u64::from(a.col) < end(b.col, b.cols)
        && u64::from(b.col) < end(a.col, a.cols)
}

/// `outer` holds every cell of `inner`.
pub(super) fn covers(outer: &CellRange, inner: &CellRange) -> bool {
    let end = |start: u32, len: u32| u64::from(start) + u64::from(len);
    outer.row <= inner.row
        && outer.col <= inner.col
        && end(outer.row, outer.rows) >= end(inner.row, inner.rows)
        && end(outer.col, outer.cols) >= end(inner.col, inner.cols)
}

impl Model {
    /// The workbook opened: its sheets are called what the helper says.
    pub(super) fn named(&mut self) {
        let mut names = Names::default();
        if let Body::Sheet(view) = &self.body {
            names.now.clone_from(&view.tabs);
            names.from.push((0, view.tabs.clone()));
        }
        self.names = names;
    }

    /// Sheet `sheet` was given `name` (sent as `request`): its tab says it from now on.
    pub(super) fn rename(&mut self, request: u64, sheet: u32, name: String) {
        self.names.asked.push((request, sheet, name));
        self.put_names();
    }

    /// The editor refused `request`: a sheet it named is called what it was.
    pub(super) fn not_renamed(&mut self, request: u64) {
        let before = self.names.asked.len();
        self.names.asked.retain(|(asked, ..)| *asked != request);
        if self.names.asked.len() != before {
            self.put_names();
            self.dirty = true;
        }
    }

    /// The editor answered content id `content`: a new one has the names asked, an earlier one (undo, redo) its own.
    pub(super) fn names_at(&mut self, content: u64) {
        let names = &mut self.names;
        let fresh = content > names.newest;
        names.newest = names.newest.max(content);
        if names.asked.is_empty() && names.from.len() < 2 {
            return;
        }
        if fresh {
            for (_, sheet, name) in names.asked.drain(..) {
                if let Some(held) = names.now.get_mut(sheet as usize) {
                    std::mem::replace(held, name).zeroize();
                }
            }
            if names.from.last().is_none_or(|(_, held)| *held != names.now) {
                names.from.push((content, names.now.clone()));
            }
        } else if let Some((_, held)) = names.from.iter().rev().find(|(id, _)| *id <= content) {
            names.now.clone_from(held);
        }
        self.put_names();
    }

    fn put_names(&mut self) {
        let Body::Sheet(view) = &mut self.body else {
            return;
        };
        view.tabs.clone_from(&self.names.now);
        for (_, sheet, name) in &self.names.asked {
            if let Some(tab) = view.tabs.get_mut(*sheet as usize) {
                tab.clone_from(name);
            }
        }
    }

    /// The rows and columns the grid has for a sheet whose filled cells take `size`.
    pub(super) fn extent_of(&self, size: (u32, u32)) -> (u32, u32) {
        if self.room { with_room(size) } else { size }
    }

    /// The block of the active sheet to ask for the cells from (`first_row`, `first_col`), `rows` × `cols`: on the
    /// block grid, inside the sheet, cut to `office_host::MAX_ASKED_CELLS`. `None`: nothing of it is in the sheet.
    pub(super) fn block(&self, first_row: u32, first_col: u32, rows: u32, cols: u32) -> Option<CellRange> {
        let Body::Sheet(view) = &self.body else {
            return None;
        };
        let (last_row, last_col) = view.extent;
        if rows == 0 || cols == 0 {
            return None;
        }
        let up = |at: u32, len: u32, grid: u32| at.saturating_add(len).div_ceil(grid).saturating_mul(grid);
        let (r0, c0) = (first_row / BLOCK_ROWS * BLOCK_ROWS, first_col / BLOCK_COLS * BLOCK_COLS);
        let r1 = up(first_row, rows, BLOCK_ROWS).min(last_row);
        let c1 = up(first_col, cols, BLOCK_COLS).min(last_col);
        if r0 >= r1 || c0 >= c1 {
            return None;
        }
        let max = office_host::MAX_ASKED_CELLS;
        let cols = (c1 - c0).min(u32::try_from(max).unwrap_or(u32::MAX));
        let rows = (r1 - r0).min(u32::try_from(max / u64::from(cols)).unwrap_or(u32::MAX).max(1));
        Some(CellRange {
            row: r0,
            col: c0,
            rows,
            cols,
        })
    }

    /// The host took the ask for `range` of `sheet`.
    pub(super) fn expect(&mut self, sheet: u32, range: CellRange) {
        self.inflight.push(Inflight {
            sheet,
            range,
            left: range.area(),
            stale: false,
        });
    }

    /// An edit was sent: every block on its way is older than it. (The helper answers in order, so a block asked
    /// after the edit comes after the stale ones.)
    pub(super) fn stale_inflight(&mut self) {
        for ask in &mut self.inflight {
            ask.stale = true;
        }
    }

    /// An answer for `range` of `sheet` came: `false` when it answers a block asked before an edit was sent.
    pub(super) fn answered(&mut self, sheet: u32, range: &CellRange) -> bool {
        let Some(at) = self
            .inflight
            .iter()
            .position(|ask| ask.sheet == sheet && covers(&ask.range, range))
        else {
            return true;
        };
        let ask = &mut self.inflight[at];
        let fresh = !ask.stale;
        ask.left = ask.left.saturating_sub(range.area());
        if ask.left == 0 {
            self.inflight.remove(at);
        }
        fresh
    }

    /// Forget that the blocks touching `range` were asked: the next draw asks for them again.
    pub(super) fn forget_asked(&mut self, range: &CellRange) {
        self.asked.retain(|asked| !touches(asked, range));
    }

    /// The editor changed these ranges: the cells held in them are overwritten and dropped, their blocks are no longer
    /// asked (the next draw asks again, and the answer replaces the block whole; the cells around the changed ones stay
    /// on screen until then), and the sheet grows to hold them (an edited one with its room past them).
    pub(super) fn edited_cells(&mut self, changed: &[(u32, CellRange)]) {
        let mut here = Vec::new();
        for (sheet, range) in changed {
            let (rows, cols) = (
                range.row.saturating_add(range.rows),
                range.col.saturating_add(range.cols),
            );
            let filled = match self.sheets.get_mut(*sheet as usize) {
                Some(size) => {
                    *size = (size.0.max(rows), size.1.max(cols));
                    *size
                }
                None => (rows, cols),
            };
            let grown = self.extent_of(filled);
            let Body::Sheet(view) = &mut self.body else {
                continue;
            };
            if view.sheet != *sheet {
                continue;
            }
            view.extent = (view.extent.0.max(grown.0), view.extent.1.max(grown.1));
            if let Some(read) = view.read.as_mut()
                && range.rows > 0
                && range.cols > 0
            {
                let cut = (
                    sheets::Cell { row: range.row, col: range.col },
                    sheets::Cell {
                        row: range.row.saturating_add(range.rows - 1),
                        col: range.col.saturating_add(range.cols - 1),
                    },
                );
                *read = read.drain(..).flat_map(|held| sheets::without(held, cut)).collect();
            }
            self.asked.retain(|asked| !touches(asked, range));
            here.push(*range);
        }
        if !here.is_empty() {
            self.remove_cells(|row, col| here.iter().any(|range| range.contains(row, col)));
        }
    }

    /// The held cells for which `gone` holds are overwritten and dropped.
    pub(super) fn remove_cells(&mut self, gone: impl Fn(u32, u32) -> bool) {
        let Body::Sheet(view) = &mut self.body else {
            return;
        };
        if !view.cells.iter().any(|cell| gone(cell.row, cell.col)) {
            return;
        }
        let mut kept = Vec::with_capacity(view.cells.len());
        for mut cell in view.cells.drain(..) {
            if gone(cell.row, cell.col) {
                cell.text.zeroize();
                if let Some(formula) = cell.formula.as_mut() {
                    formula.zeroize();
                }
            } else {
                kept.push(cell);
            }
        }
        view.cells = kept;
        self.index = view
            .cells
            .iter()
            .enumerate()
            .map(|(at, cell)| ((cell.row, cell.col), at))
            .collect();
    }

    pub(super) fn remember(&mut self, range: CellRange) {
        if self.asked.len() >= ASKED_BLOCKS_KEPT {
            self.asked.remove(0);
        }
        self.asked.push(range);
    }

    /// The view moved to sheet `sheet`: the cells held of the other one are overwritten and dropped. `false`: no such
    /// sheet.
    pub(super) fn switch_sheet(&mut self, sheet: u32) -> bool {
        let count = self.sheets.len() as u64 + u64::from(self.more);
        if u64::from(sheet) >= count {
            return false;
        }
        // A sheet past the named ones has no size here: the protocol's largest sheet bounds it.
        let extent = self
            .sheets
            .get(sheet as usize)
            .map(|size| self.extent_of(*size))
            .unwrap_or((check::MAX_SHEET_ROWS, check::MAX_SHEET_COLS));
        let Body::Sheet(view) = &mut self.body else {
            return false;
        };
        for cell in &mut view.cells {
            cell.text.zeroize();
            if let Some(formula) = cell.formula.as_mut() {
                formula.zeroize();
            }
        }
        view.formula.zeroize();
        view.cells.clear();
        view.col_widths.clear();
        view.row_heights.clear();
        view.merges.clear();
        view.anchors.clear();
        view.frozen = (0, 0);
        view.selection = None;
        view.read = Some(Vec::new());
        view.missing_content = false;
        view.current = sheets::Cell { row: 0, col: 0 };
        view.top_left = sheets::Cell { row: 0, col: 0 };
        view.sheet = sheet;
        if (sheet as usize) < view.tabs.len() {
            view.active = sheet as usize;
        }
        view.extent = extent;
        self.index.clear();
        self.asked.clear();
        self.dirty = true;
        true
    }

    /// `data` (the cells of `range`) into the sheet, by place: a cell held at the same place is replaced (its text
    /// overwritten first), sizes per column and row, merges, the frozen panes and the anchors once each.
    pub(super) fn merge(&mut self, range: CellRange, data: CellData) {
        // A re-asked block replaces the old one whole: a cell the answer does not have is empty now.
        self.remove_cells(|row, col| range.contains(row, col));
        let Body::Sheet(view) = &mut self.body else {
            return;
        };
        if let Some(read) = view.read.as_mut()
            && range.rows > 0
            && range.cols > 0
        {
            let mut block = (
                sheets::Cell { row: range.row, col: range.col },
                sheets::Cell {
                    row: range.row.saturating_add(range.rows - 1),
                    col: range.col.saturating_add(range.cols - 1),
                },
            );
            *read = read.drain(..).flat_map(|held| sheets::without(held, block)).collect();
            let join = read.iter().position(|held| {
                held.0.col == block.0.col
                    && held.1.col == block.1.col
                    && (held.1.row.checked_add(1) == Some(block.0.row)
                        || block.1.row.checked_add(1) == Some(held.0.row))
            });
            match join {
                Some(at) => {
                    let held = read[at];
                    block = (
                        sheets::Cell { row: held.0.row.min(block.0.row), col: block.0.col },
                        sheets::Cell { row: held.1.row.max(block.1.row), col: block.1.col },
                    );
                    read[at] = block;
                }
                None => read.push(block),
            }
        }
        let CellData {
            cells,
            col_widths,
            row_heights,
            merges,
            frozen,
            anchors,
            missing_content,
        } = data;
        for cell in cells {
            let new = sheets::CellText {
                row: cell.row,
                col: cell.col,
                text: cell.text,
                right_aligned: cell.align == Align::Right,
                bold: cell.bold,
                value: cell.value,
                formula: cell.formula,
            };
            match self.index.get(&(new.row, new.col)) {
                Some(&at) => {
                    let old = &mut view.cells[at];
                    old.text.zeroize();
                    if let Some(formula) = old.formula.as_mut() {
                        formula.zeroize();
                    }
                    *old = new;
                }
                None => {
                    self.index.insert((new.row, new.col), view.cells.len());
                    view.cells.push(new);
                }
            }
        }
        put_sizes(&mut view.col_widths, range.col, &col_widths, DEFAULT_COL_PT);
        put_sizes(&mut view.row_heights, range.row, &row_heights, DEFAULT_ROW_PT);
        // Held once each and capped, and the frozen panes the largest reported (`sheets_bounds`).
        view.hold_merges(merges.into_iter().map(|merge| {
            (
                sheets::Cell {
                    row: merge.row,
                    col: merge.col,
                },
                sheets::Cell {
                    row: merge.row + merge.rows.saturating_sub(1),
                    col: merge.col + merge.cols.saturating_sub(1),
                },
            )
        }));
        view.hold_frozen(frozen.rows, frozen.cols);
        for anchor in anchors {
            let placed = SheetAnchor {
                anchor: anchor.id,
                from: sheets::Cell {
                    row: anchor.from_row,
                    col: anchor.from_col,
                },
                to: sheets::Cell {
                    row: anchor.to_row,
                    col: anchor.to_col,
                },
                x_pt: anchor.x_pt,
                y_pt: anchor.y_pt,
                w_pt: anchor.w_pt,
                h_pt: anchor.h_pt,
            };
            match view.anchors.iter_mut().find(|held| held.anchor == placed.anchor) {
                Some(held) => *held = placed,
                None => view.anchors.push(placed),
            }
        }
        view.missing_content |= missing_content;
    }
}

/// Sizes from `start` on, into `sizes` (one per column or row from 0; a gap is filled with `default`).
fn put_sizes(sizes: &mut Vec<f32>, start: u32, new: &[f32], default: f32) {
    let start = start as usize;
    if sizes.len() < start + new.len() {
        sizes.resize(start + new.len(), default);
    }
    sizes[start..start + new.len()].copy_from_slice(new);
}
