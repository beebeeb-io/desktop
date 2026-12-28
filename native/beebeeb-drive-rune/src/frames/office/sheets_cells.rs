//! The cells of a sheet, in blocks that its copies share. Child of `sheets.rs`.
//!
//! The renderer's side (`engine_host/viewer_office`) and the window each hold a copy of the open sheet, and every
//! answer makes a new one: only the blocks an answer changes are written again. A block also knows which of its places
//! an answer covered, so an empty cell is told from one that has not come.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use zeroize::Zeroize;

use super::{Cell, CellText, bounds};

/// Cells are held and asked in blocks of this many rows and columns.
pub const BLOCK_ROWS: u32 = 32;
pub const BLOCK_COLS: u32 = 8;

/// How many blocks one ask of [`Cells::missing`] names at most (8,192 cells), and how many of them side by side (256
/// columns).
const ASK_BLOCKS: u32 = 32;

/// Cells by (first row, first column, rows, columns).
type Range = (u32, u32, u32, u32);
/// The same by (first row, last row, first column, last column), ends included.
type Bounds = (u32, u32, u32, u32);

fn bounds_of((row, col, rows, cols): Range) -> Option<Bounds> {
    (rows > 0 && cols > 0).then(|| (row, row.saturating_add(rows - 1), col, col.saturating_add(cols - 1)))
}

/// A held cell goes: its words are overwritten.
fn wipe(cell: &mut CellText) {
    cell.text.zeroize();
    if let Some(formula) = cell.formula.as_mut() {
        formula.zeroize();
    }
    cell.value = None;
}

/// One block: its cells by row, then column, and which of its places an answer covered (an empty cell is not sent).
#[derive(Clone, Default, PartialEq)]
struct Block {
    cells: Vec<CellText>,
    /// Bit `(row % 32) * 8 + col % 8`.
    have: [u64; 4],
}

impl Drop for Block {
    fn drop(&mut self) {
        self.cells.iter_mut().for_each(wipe);
    }
}

/// The block that holds a cell.
fn key_of(row: u32, col: u32) -> (u32, u32) {
    (row / BLOCK_ROWS, col / BLOCK_COLS)
}

/// The block and the bounds share a cell.
fn touches(key: (u32, u32), (r0, r1, c0, c1): Bounds) -> bool {
    (r0 / BLOCK_ROWS..=r1 / BLOCK_ROWS).contains(&key.0) && (c0 / BLOCK_COLS..=c1 / BLOCK_COLS).contains(&key.1)
}

/// The bits of the places of block `key` that lie in the bounds (which touch it).
fn mask(key: (u32, u32), (r0, r1, c0, c1): Bounds) -> [u64; 4] {
    let (row, col) = (key.0 * BLOCK_ROWS, key.1 * BLOCK_COLS);
    let (from, to) = (r0.max(row) - row, r1.min(row + BLOCK_ROWS - 1) - row);
    let (left, right) = (c0.max(col) - col, c1.min(col + BLOCK_COLS - 1) - col);
    let line = (left..=right).fold(0u64, |line, c| line | 1 << c);
    let mut out = [0; 4];
    for r in from..=to {
        out[(r / 8) as usize] |= line << (r % 8 * BLOCK_COLS);
    }
    out
}

/// What the window shows of the sheet, told to every copy of it ([`Cells::look`]).
#[derive(Default)]
struct Place {
    near: Option<Cell>,
    keep: Option<(Cell, Cell)>,
    /// What the last frame drew from.
    drawn: Vec<Range>,
}

/// The cells of a sheet. A copy shares the blocks, so handing the sheet to the window costs no copy of its words.
#[derive(Clone, Default)]
pub struct Cells {
    blocks: BTreeMap<(u32, u32), Arc<Block>>,
    /// Cells come as they are asked. `false`: all of the sheet is here (the board's sheet, a test's).
    live: bool,
    /// Shared by the copies: the window scrolls its copy, and the one the answers go into lets go by it.
    place: Arc<Mutex<Place>>,
}

impl Cells {
    /// The cells of a sheet that come as they are asked: none yet.
    pub fn live() -> Cells {
        Cells {
            live: true,
            ..Cells::default()
        }
    }

    /// `cell` in its place; the one that was there goes.
    pub fn push(&mut self, cell: CellText) {
        let block = Arc::make_mut(self.blocks.entry(key_of(cell.row, cell.col)).or_default());
        match block.cells.binary_search_by_key(&(cell.row, cell.col), |c| (c.row, c.col)) {
            Ok(at) => wipe(&mut std::mem::replace(&mut block.cells[at], cell)),
            Err(at) => block.cells.insert(at, cell),
        }
    }

    /// Nothing is held any more.
    pub fn clear(&mut self) {
        self.blocks.clear();
    }

    /// Block by block, in a block by row, then column.
    pub fn iter(&self) -> impl Iterator<Item = &CellText> {
        self.blocks.values().flat_map(|block| block.cells.iter())
    }

    /// How many cells have something in them.
    pub fn len(&self) -> usize {
        self.blocks.values().map(|block| block.cells.len()).sum()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn at(&self, row: u32, col: u32) -> Option<&CellText> {
        let block = self.blocks.get(&key_of(row, col))?;
        let at = block.cells.binary_search_by_key(&(row, col), |c| (c.row, c.col)).ok()?;
        block.cells.get(at)
    }

    /// The blocks held that the bounds touch.
    fn touched(&self, within: Bounds) -> impl Iterator<Item = (&(u32, u32), &Arc<Block>)> {
        self.blocks
            .range((within.0 / BLOCK_ROWS, 0)..=(within.1 / BLOCK_ROWS, u32::MAX))
            .filter(move |(key, _)| touches(**key, within))
    }

    /// The cells held in rows `r0` to `r1` and columns `c0` to `c1`, ends included; the first is not past the last.
    pub fn in_rect(&self, r0: u32, r1: u32, c0: u32, c1: u32) -> impl Iterator<Item = &CellText> {
        self.touched((r0, r1, c0, c1))
            .flat_map(|(_, block)| block.cells.iter())
            .filter(move |c| (r0..=r1).contains(&c.row) && (c0..=c1).contains(&c.col))
    }

    /// The cells of the range go, and are no longer here.
    pub fn clear_range(&mut self, row: u32, col: u32, rows: u32, cols: u32) {
        let Some(gone) = bounds_of((row, col, rows, cols)) else {
            return;
        };
        let (r0, r1, c0, c1) = gone;
        let inside = |c: &CellText| (r0..=r1).contains(&c.row) && (c0..=c1).contains(&c.col);
        let hit: Vec<(u32, u32)> = self
            .touched(gone)
            .filter(|(key, block)| {
                let bits = mask(**key, gone);
                block.have.iter().zip(bits).any(|(have, bit)| have & bit != 0) || block.cells.iter().any(inside)
            })
            .map(|(key, _)| *key)
            .collect();
        for key in hit {
            let Some(held) = self.blocks.get_mut(&key) else {
                continue;
            };
            let block = Arc::make_mut(held);
            for (have, bit) in block.have.iter_mut().zip(mask(key, gone)) {
                *have &= !bit;
            }
            block.cells.retain_mut(|c| {
                let goes = inside(c);
                if goes {
                    wipe(c);
                }
                !goes
            });
            if block.cells.is_empty() && block.have == [0; 4] {
                self.blocks.remove(&key);
            }
        }
    }

    /// An answer covered the range: what it did not name there is empty.
    pub fn held(&mut self, row: u32, col: u32, rows: u32, cols: u32) {
        let Some(here) = bounds_of((row, col, rows, cols)) else {
            return;
        };
        for key in keys(here) {
            let block = Arc::make_mut(self.blocks.entry(key).or_default());
            for (have, bit) in block.have.iter_mut().zip(mask(key, here)) {
                *have |= bit;
            }
        }
    }

    /// Every place of block `key` inside the bounds is here.
    fn has(&self, key: (u32, u32), within: Bounds) -> bool {
        self.blocks
            .get(&key)
            .is_some_and(|block| block.have.iter().zip(mask(key, within)).all(|(have, bit)| have & bit == bit))
    }

    /// Every cell of the range is here, the empty ones too.
    pub fn holds(&self, row: u32, col: u32, rows: u32, cols: u32) -> bool {
        !self.live || bounds_of((row, col, rows, cols)).is_none_or(|within| keys(within).all(|key| self.has(key, within)))
    }

    /// The next cells of the range to ask, from its first block that is not here whole: on the block grid, cut to the
    /// range, at most 256 columns wide and 8,192 cells. `None`: all of it is here. The range is cut in the same pieces
    /// every time, so what is left of an ask answered in parts lies inside that ask.
    pub fn missing(&self, row: u32, col: u32, rows: u32, cols: u32) -> Option<Range> {
        let within = bounds_of((row, col, rows, cols)).filter(|_| self.live)?;
        let (r0, r1, c0, c1) = within;
        let (top, left) = keys(within).find(|key| !self.has(*key, within))?;
        let (first_row, last_row) = (r0 / BLOCK_ROWS, r1 / BLOCK_ROWS);
        let (first_col, last_col) = (c0 / BLOCK_COLS, c1 / BLOCK_COLS);
        let piece = first_col + (left - first_col) / ASK_BLOCKS * ASK_BLOCKS;
        let right = (piece + ASK_BLOCKS - 1).min(last_col);
        let tall = ASK_BLOCKS / (right - piece + 1);
        let bottom = (first_row + (top - first_row) / tall * tall + tall - 1).min(last_row);
        let (row, col) = ((top * BLOCK_ROWS).max(r0), (left * BLOCK_COLS).max(c0));
        let end_row = r1.min(bottom * BLOCK_ROWS + (BLOCK_ROWS - 1));
        let end_col = c1.min(right * BLOCK_COLS + (BLOCK_COLS - 1));
        Some((row, col, end_row - row + 1, end_col - col + 1))
    }

    /// The window shows the sheet from `near`, draws from the ranges `drawn`, and needs the cells of `keep`.
    pub fn look(&self, near: Cell, keep: Option<(Cell, Cell)>, drawn: Vec<Range>) {
        *self.place.lock().unwrap_or_else(PoisonError::into_inner) = Place {
            near: Some(near),
            keep,
            drawn,
        };
    }

    /// The first cell the window shows, and the selection whose cells it needs, as it last said ([`Cells::look`]).
    pub fn place(&self) -> (Cell, Option<(Cell, Cell)>) {
        let place = self.place.lock().unwrap_or_else(PoisonError::into_inner);
        (place.near.unwrap_or(Cell { row: 0, col: 0 }), place.keep)
    }

    /// Over `most` blocks the farthest from `near` go; the answer is their ranges. A block that touches `keep`, or that
    /// the window draws from, never goes and is not counted: what goes is not asked again by the next frame.
    pub fn trim(&mut self, most: usize, near: Cell, keep: Option<(Cell, Cell)>) -> Vec<Range> {
        if self.blocks.len() <= most {
            return Vec::new();
        }
        let mut stay: Vec<Bounds> = keep.map(bounds).into_iter().collect();
        {
            let place = self.place.lock().unwrap_or_else(PoisonError::into_inner);
            stay.extend(place.drawn.iter().filter_map(|range| bounds_of(*range)));
        }
        let here = key_of(near.row, near.col);
        let mut free: Vec<(u32, (u32, u32))> = self
            .blocks
            .keys()
            .filter(|key| !stay.iter().any(|within| touches(**key, *within)))
            .map(|key| (key.0.abs_diff(here.0).saturating_add(key.1.abs_diff(here.1)), *key))
            .collect();
        if free.len() <= most {
            return Vec::new();
        }
        free.sort_unstable();
        free.drain(most..)
            .map(|(_, key)| {
                self.blocks.remove(&key);
                (key.0 * BLOCK_ROWS, key.1 * BLOCK_COLS, BLOCK_ROWS, BLOCK_COLS)
            })
            .collect()
    }
}

/// The blocks of the bounds, row by row.
fn keys((r0, r1, c0, c1): Bounds) -> impl Iterator<Item = (u32, u32)> {
    (r0 / BLOCK_ROWS..=r1 / BLOCK_ROWS)
        .flat_map(move |row| (c0 / BLOCK_COLS..=c1 / BLOCK_COLS).map(move |col| (row, col)))
}

/// The same cells, however they came.
impl PartialEq for Cells {
    fn eq(&self, other: &Cells) -> bool {
        self.blocks == other.blocks
    }
}

impl FromIterator<CellText> for Cells {
    fn from_iter<I: IntoIterator<Item = CellText>>(cells: I) -> Cells {
        let mut out = Cells::default();
        cells.into_iter().for_each(|cell| out.push(cell));
        out
    }
}

impl From<Vec<CellText>> for Cells {
    fn from(cells: Vec<CellText>) -> Cells {
        cells.into_iter().collect()
    }
}

impl<'a> IntoIterator for &'a Cells {
    type Item = &'a CellText;
    type IntoIter = Box<dyn Iterator<Item = &'a CellText> + 'a>;
    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(row: u32, col: u32) -> CellText {
        CellText {
            row,
            col,
            text: format!("{row} {col}"),
            right_aligned: false,
            bold: false,
            value: None,
            formula: None,
        }
    }

    #[test]
    fn office_sheets_cells_a_copy_shares_its_blocks() {
        let mut cells: Cells = vec![cell(0, 0), cell(40, 0)].into();
        let copy = cells.clone();
        assert!(cells.blocks.iter().all(|(key, block)| Arc::ptr_eq(block, &copy.blocks[key])));
        cells.push(cell(1, 1));
        assert!(!Arc::ptr_eq(&cells.blocks[&(0, 0)], &copy.blocks[&(0, 0)]), "the changed block is its own");
        assert!(Arc::ptr_eq(&cells.blocks[&(1, 0)], &copy.blocks[&(1, 0)]), "the other one is still shared");
        assert_eq!((cells.len(), copy.len()), (3, 2));
    }

    #[test]
    fn office_sheets_cells_a_cleared_range_leaves_the_cells_around_it() {
        let mut cells = Cells::live();
        for row in 30..35 {
            for col in 6..10 {
                cells.push(cell(row, col));
            }
        }
        cells.held(0, 0, 64, 16);
        cells.clear_range(31, 7, 3, 2);
        assert_eq!(cells.len(), 20 - 6);
        assert!(cells.at(32, 7).is_none() && !cells.holds(32, 7, 1, 1));
        for (row, col) in [(30, 7), (34, 8), (31, 6), (33, 9)] {
            assert!(cells.at(row, col).is_some() && cells.holds(row, col, 1, 1), "({row}, {col}) stays");
        }
        cells.clear_range(0, 0, u32::MAX, u32::MAX);
        assert!(cells.is_empty() && cells.blocks.is_empty());
    }

    #[test]
    fn office_sheets_cells_missing_walks_a_range_to_its_end() {
        let mut cells = Cells::live();
        let (row, col, rows, cols) = (5, 3, 3_000, 300);
        let mut asks = 0;
        while let Some((r, c, h, w)) = cells.missing(row, col, rows, cols) {
            assert!(w <= 256 && h * w <= 8_192, "{h} x {w}");
            assert!(r >= row && c >= col && r + h <= row + rows && c + w <= col + cols, "inside the range");
            assert!(!cells.holds(r, c, h, w));
            cells.held(r, c, h, w);
            asks += 1;
            assert!(asks < 1_000, "it ends");
        }
        assert!(cells.holds(row, col, rows, cols));
        // The rest of an ask answered in halves lies inside that ask.
        let mut cells = Cells::live();
        assert_eq!(cells.missing(0, 1, 5_000, 1), Some((0, 1, 1_024, 1)));
        cells.held(0, 0, 512, 8);
        assert_eq!(cells.missing(0, 1, 5_000, 1), Some((512, 1, 512, 1)));
        assert_eq!(Cells::default().missing(0, 0, 10, 10), None, "all of a sheet that is not live is here");
    }

    #[test]
    fn office_sheets_cells_trim_keeps_the_selection_and_what_is_near_the_view() {
        let at = |row| Cell { row, col: 0 };
        let mut cells = Cells::live();
        cells.held(0, 0, 100 * BLOCK_ROWS, BLOCK_COLS);
        cells.look(at(1_600), None, vec![(0, 0, 1, 8)]);
        let gone = cells.trim(10, at(1_600), Some((at(3_199), at(3_100))));
        assert!(cells.holds(3_100, 0, 100, 8), "the selection");
        assert!(cells.holds(0, 0, 32, 8), "what is drawn, however far");
        assert!(cells.holds(1_600 - 4 * 32, 0, 8 * 32, 8), "what is near the view");
        assert!(!cells.holds(640, 0, 1, 1) && !cells.holds(2_560, 0, 1, 1));
        assert_eq!(cells.blocks.len(), 10 + 4 + 1);
        assert_eq!(gone.len(), 100 - 15);
        assert!(gone.iter().all(|(row, col, rows, cols)| !cells.holds(*row, *col, *rows, *cols)));
    }
}
