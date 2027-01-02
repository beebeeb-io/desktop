//! A CSV or TSV as a table (DW-1514): the first row as the columns' names, numbers right-aligned
//! in tabular figures, one cell selected (outlined, neutral). A press on a column's name sorts by
//! it; the rows scroll under the names.

use rune::tok::Family;
use rune::{col, row, Align, El, TextStyle};

use super::chrome::{Dot, Status};
use super::media::TABLE_KEY;
use super::source::TableDoc;
use super::{details, style, Ui};
use crate::theme::scale;
use crate::theme::tokens::Theme;
use crate::ui::kit;
use crate::State;

/// A cell: 12.5px. Its line is as high as the font's own (15.25 for Inter at this size).
const CELL: TextStyle = TextStyle::new(12.5, 400.0).lh(15.25);
const CELL_MONO: TextStyle = TextStyle::new(12.5, 400.0).family(Family::Mono).lh(15.25);
const HEAD: TextStyle = TextStyle::new(12.5, 600.0).lh(15.25);
const HEAD_H: f32 = 31.25;
const ROW_H: f32 = 29.5;
/// A cell's padding left and right (`px-3`).
const PAD: f32 = 12.0;

/// None: the frame's Edit opens the table in Sheets (DW-1508), which is not built.
pub fn tools() -> Vec<El> {
    Vec::new()
}

pub fn status() -> Status {
    Status {
        dot: Dot::Green,
        text: details::DECRYPTED_HERE.into(),
        details: "Space for Preview".into(),
    }
}

/// The columns' shares of the table's width: each as wide as its widest value with its padding,
/// and what is left shared out in the same proportion (how a browser lays an automatic table out).
pub fn shares(doc: &TableDoc) -> Vec<f32> {
    let content: Vec<f32> = doc
        .columns
        .iter()
        .enumerate()
        .map(|(c, column)| {
            let style = if column.numeric { CELL_MONO } else { CELL };
            let cells = doc
                .rows
                .iter()
                .filter_map(|row| row.get(c))
                .map(|v| rune::text::advance(v, style))
                .fold(0.0_f32, f32::max);
            cells.max(rune::text::advance(&column.name, HEAD)) + 2.0 * PAD
        })
        .collect();
    let sum: f32 = content.iter().sum();
    content.iter().map(|w| if sum > 0.0 { w / sum } else { 0.0 }).collect()
}

pub fn body(ui: &Ui, doc: &TableDoc, t: &Theme) -> El {
    let rows: Vec<Vec<String>> = ui.table_rows().into_iter().cloned().collect();
    body_in(ui, doc, &shares(doc), t, "viewer-body", rows.len(), move |r| rows.get(r).cloned())
}

/// Row `r` of the table: `values` in `columns` (numeric or not, and the share of the width), its cell outlined when it
/// is the `selected` one.
fn table_row(
    r: usize,
    mut values: Vec<String>,
    columns: &[(bool, f32)],
    selected: Option<(usize, usize)>,
    t: &Theme,
) -> El {
    let mut line = row().key(format!("csv-row-{r}")).role("row").w_full().h(ROW_H);
    for (c, (numeric, share)) in columns.iter().enumerate() {
        let selected = selected == Some((r, c));
        let value = values.get_mut(c).map(std::mem::take).unwrap_or_default();
        let mut cell = kit::label(
            format!("csv-{r}-{c}"),
            value,
            if *numeric { CELL_MONO } else { CELL },
            t.text,
        )
        .role("cell")
        .checked(selected)
        .w_frac(*share)
        .h(ROW_H)
        .px(PAD)
        .pt(6.875)
        .align(if *numeric { Align::End } else { Align::Start })
        .border_sides([0.0, 0.0, kit::HAIR, 0.0], t.separator)
        .cursor(rune::Cursor::Pointer)
        .on_press(move |s: &mut State| {
            if let Some(ui) = super::ui(s) {
                ui.select_cell(r, c);
            }
        });
        if selected {
            // Outlined, neutral: never Amber.
            cell = cell.box_shadow(rune::Shadow {
                x: 0.0,
                y: 0.0,
                blur: 0.0,
                spread: 2.0,
                color: t.text,
                inset: true,
            });
        }
        line = line.child(cell);
    }
    line
}

/// How many rows a table is drawn with whole; of a longer one only the rows in and near the window are built.
const DRAWN_WHOLE: usize = 60;

/// [`body`] rooted at `root_key` (the live preview roots elsewhere than the editor), its columns as wide as `shares`
/// says. `row_at` gives the values of the row shown at a place.
pub fn body_in(
    ui: &Ui,
    doc: &TableDoc,
    shares: &[f32],
    t: &Theme,
    root_key: &str,
    count: usize,
    row_at: impl Fn(usize) -> Option<Vec<String>> + 'static,
) -> El {
    let mut head = row().key("csv-head").role("row").w_full().h(HEAD_H);
    for (c, column) in doc.columns.iter().enumerate() {
        let sorted = ui.media.sort.filter(|(by, _)| *by == c).map(|(_, ascending)| ascending);
        head = head.child(
            kit::label(format!("csv-th-{c}"), column.name.clone(), HEAD, t.text_secondary)
                .role("columnheader")
                .sorted(sorted)
                .w_frac(shares[c])
                .h(HEAD_H)
                .px(PAD)
                .pt(8.0)
                .align(if column.numeric { Align::End } else { Align::Start })
                .border_sides([0.0, 0.0, kit::HAIR, 0.0], t.separator)
                .focusable(true)
                .focus_ring(2.0, -2.0, t.accent_deep)
                .cursor(rune::Cursor::Pointer)
                .on_press(move |s: &mut State| {
                    if let Some(ui) = super::ui(s) {
                        ui.sort_by(c);
                    }
                }),
        );
    }
    let columns: Vec<(bool, f32)> = doc.columns.iter().map(|c| c.numeric).zip(shares.iter().copied()).collect();
    let theme = *t;
    let draw = move |r: usize, selected| table_row(r, row_at(r).unwrap_or_default(), &columns, selected, &theme);
    let rows = col()
        .key("csv-rows")
        .w_full()
        .shrink()
        .min_h(0.0)
        .scroll(rune::ScrollSpec { stick_bottom: false });
    let rows = if count <= DRAWN_WHOLE {
        rows.children((0..count).map(|r| draw(r, ui.media.cell)))
    } else {
        rows.child(
            col()
                .key("csv-list")
                .w_full()
                .growth(rune::GrowthSpec::default())
                .virtual_rows(
                    count,
                    ROW_H,
                    |_: &State, r| std::borrow::Cow::Owned(format!("csv-row-{r}")),
                    move |s: &State, r| draw(r, s.viewer.ui.as_ref().and_then(|ui| ui.media.cell)),
                )
                .virtual_rows_version(count),
        )
    };
    let table = col()
        .key(TABLE_KEY)
        .role("grid")
        .label(format!("{} columns, {} rows", doc.columns.len(), doc.total_rows))
        .w_full()
        .shrink()
        .min_h(0.0)
        .radius(8.0)
        .fill(t.card)
        .box_shadow(kit::ring(kit::HAIR, t.separator))
        .focusable(true)
        .focus_ring(2.0, 2.0, t.accent_deep)
        // The ring is outside the table's box, so what clips the corners is a box inside it.
        .child(
            col()
                .key("csv-clip")
                .w_full()
                .shrink()
                .min_h(0.0)
                .clip_rounded(8.0)
                .child(head)
                .child(rows),
        );
    col()
        .key(root_key.to_string())
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .padding(scale::space::S16)
        .fill(style::stage(t))
        .clip_rounded(0.0)
        .child(table)
}
