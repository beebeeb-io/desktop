//! A list with named columns (`.mk-listwrap` > `.mk-thead` + `.mk-rows`): Name, a date, a
//! size, one column in words or with a person, and the PC state where the section has it.

use super::style;
use crate::theme::icons;
use crate::theme::tokens::{Theme, radius, type_};
use crate::ui::file_list::{PcState, pc_glyph};
use crate::theme::file_icons::icon_for;
use crate::ui::file_icon::file_icon;
use crate::ui::kit;
use rune::{Align, Color, El, Icon, col, el, row};

const GAP: f32 = 12.0;
const DATE_W: f32 = 132.0;
const SIZE_W: f32 = 84.0;

/// What a row's tile shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder,
    Document,
    Sheet,
    /// A photo, with its thumbnail when the source has one. Without: the plain tile and glyph
    /// of a document, never a picture that is not the photo's.
    Photo(Option<Thumb>),
}

/// A thumbnail a source hands over. Today these are the board's two sample pictures (the
/// fixtures' data); the engine's pixels become a third variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Thumb {
    /// `.mk-ph4`: leaves.
    BoardLeaves,
    /// `.mk-ph5`: a harbour at dusk.
    BoardDusk,
}

impl Kind {
    pub fn icon(self) -> &'static Icon {
        match self {
            Kind::Folder => &icons::FILES,
            Kind::Sheet => &icons::DOC_SPREADSHEET,
            Kind::Document | Kind::Photo(_) => &icons::DOC_GENERIC,
        }
    }
}

/// The fourth column's cell.
#[derive(Clone, Debug, PartialEq)]
pub enum Extra {
    Words(String),
    Person { initials: String, name: String, hue: char },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub date: String,
    pub size: String,
    pub extra: Extra,
    pub pc: Option<PcState>,
    /// The copy on this PC is older than a version in Beebeeb that this account can't open.
    pub newer_not_opened: bool,
    /// The size in bytes, as the source knows it (a folder: `None`): what Sort by size orders by, never the drawn words.
    pub bytes: Option<u64>,
    /// The time the date column shows, Unix seconds, as the source knows it: what Sort by date orders by.
    pub at: Option<i64>,
}

/// The column set of one section.
#[derive(Clone, Copy)]
pub struct Columns {
    /// Header words: name, date, size, extra, PC ("" where the section has no PC column).
    pub names: [&'static str; 5],
    pub extra_w: f32,
    pub pc_w: f32,
}

/// The board's sample photo for a list tile (`.mk-ph4`).
fn photo(tile: El) -> El {
    let stop = |r: u8, g: u8, b: u8| rune::color::hex(&format!("#{r:02x}{g:02x}{b:02x}")).unwrap_or(Color::BLACK);
    tile.linear_gradient(
        200.0_f32.to_radians(),
        [
            (0.0, stop(199, 214, 176)),
            (0.6, stop(108, 141, 98)),
            (1.0, stop(47, 70, 52)),
        ],
    )
}

/// A tile `d` points across (`.mk-ftile`). Keys: `<key>-tile` and `<icon_key>`.
#[allow(clippy::too_many_arguments)]
pub fn tile(key: &str, icon_key: String, name: &str, kind: Kind, d: f32, r: f32, glyph: f32, t: &Theme) -> El {
    let tile = el()
        .key(format!("{key}-tile"))
        .size(d, d)
        .radius(r)
        .clip_rounded(r)
        .center();
    match kind {
        Kind::Photo(Some(Thumb::BoardLeaves)) => return photo(tile),
        Kind::Photo(Some(Thumb::BoardDusk)) => return crate::ui::file_list::thumbnail(tile),
        _ => {}
    }
    let fi = icon_for(name, kind == Kind::Folder, None);
    tile.fill(t.tile).child(file_icon(icon_key, fi, glyph, t))
}

/// The column headers (`.mk-thead`); the date column carries the sort arrow (newest first).
pub fn header(c: &Columns, t: &Theme) -> El {
    let head = |key: &'static str, words: &'static str| kit::label(key, words, type_::COLUMN_HEADER, t.text_tertiary);
    let mut pc = row().key("col-pc-cell").role("columnheader").w(c.pc_w).center();
    if !c.names[4].is_empty() {
        pc = pc.label(concat!("On ", beebeeb_engine::device_word!())).child(head("col-pc", c.names[4]));
    }
    row()
        .key("column-headers")
        .role("row")
        .h(28.0)
        .w_full()
        .mt(4.0)
        .px(crate::theme::scale::space::S20)
        .gap(GAP)
        .center_y()
        .border_sides([0.0, 0.0, kit::HAIR, 0.0], t.separator)
        .border_layout()
        .child(
            row()
                .key("col-name-cell")
                .role("columnheader")
                .grow(1.0)
                .min_w(0.0)
                .center_y()
                .child(head("col-name", c.names[0])),
        )
        .child(
            row()
                .key("col-date-cell")
                .role("columnheader")
                .sorted(Some(false))
                .w(DATE_W)
                .center_y()
                .gap(3.0)
                .child(head("col-date", c.names[1]))
                .child(kit::glyph("sort-arrow", &icons::CHEVRON_DOWN, 11.0, t.text_tertiary)),
        )
        .child(
            row()
                .key("col-size-cell")
                .role("columnheader")
                .w(SIZE_W)
                .center_y()
                .justify_end()
                .child(head("col-size", c.names[2])),
        )
        .child(
            row()
                .key("col-shared-cell")
                .role("columnheader")
                .w(c.extra_w)
                .center_y()
                .child(head("col-shared", c.names[3])),
        )
        .child(pc)
}

/// One row (`.mk-row`). Keys: `row-<i>` and `row-<i>-tile|icon|name|date|size|dash|from-avatar|from|pc`.
pub fn table_row(i: usize, r: &Row, selected: bool, c: &Columns, t: &Theme) -> El {
    let k = format!("row-{i}");
    let meta = if selected { t.text_secondary } else { t.text_tertiary };
    let name = row()
        .key("name-cell")
        .grow(1.0)
        .min_w(0.0)
        .center_y()
        .gap(crate::theme::scale::space::S8)
        .child(tile(&k, format!("{k}-icon"), &r.name, r.kind, 22.0, 6.0, 14.0, t))
        .child(
            kit::label(format!("{k}-name"), r.name.clone(), type_::LIST_ITEM, t.text)
                .truncate()
                .min_w(0.0),
        );
    let extra = match &r.extra {
        Extra::Words(words) => row().key("extra-cell").w(c.extra_w).min_w(0.0).center_y().child(
            kit::label(format!("{k}-dash"), words.clone(), style::CELL, meta)
                .truncate()
                .min_w(0.0),
        ),
        Extra::Person { initials, name, hue } => row()
            .key("extra-cell")
            .w(c.extra_w)
            .min_w(0.0)
            .center_y()
            .gap(crate::theme::scale::space::S6)
            .child(kit::avatar(
                format!("{k}-from-avatar"),
                initials,
                20.0,
                super::hue(*hue),
                t.bg,
                t,
            ))
            .child(
                kit::label(format!("{k}-from"), name.clone(), style::CELL, meta)
                    .truncate()
                    .min_w(0.0),
            ),
    };
    let mut pc = el().key("pc-cell").w(c.pc_w).center();
    if r.newer_not_opened {
        let words = crate::frames::files::list::NEWER_WORDS;
        pc = pc.child(crate::frames::files::list::notice_glyph(format!("{k}-pc"), "newer-not-opened", words, t));
    } else if let Some(state) = r.pc {
        pc = pc.child(pc_glyph(format!("{k}-pc"), state, t.bg, t));
    }
    row()
        .key(k.clone())
        .role("listitem")
        .label(&r.name)
        .h(30.0)
        .w_full()
        .px(crate::theme::scale::space::S14)
        .gap(GAP)
        .center_y()
        .radius(radius::CONTROL)
        .fill(if selected { t.selection_row } else { Color::TRANSPARENT })
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .focus_selected(selected)
        .child(name)
        .child(
            kit::label(format!("{k}-date"), r.date.clone(), style::CELL_MONO, meta)
                .w(DATE_W)
                .truncate(),
        )
        .child(
            kit::label(format!("{k}-size"), r.size.clone(), style::CELL_MONO, meta)
                .w(SIZE_W)
                .align(Align::End),
        )
        .child(extra)
        .child(pc)
}

/// The rows' well (`.mk-rows`); the caller adds `table_row`s with their handlers.
pub fn rows(name: &str, rows: Vec<El>) -> El {
    col()
        .key("rows")
        .role("list")
        .label(name)
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .py(crate::theme::scale::space::S4)
        .px(crate::theme::scale::space::S6)
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .children(rows)
}

#[cfg(test)]
mod icon_tests {
    use super::*;
    use crate::theme::file_icon_colors::tint_color;
    use crate::theme::file_icons::Tint;
    use crate::theme::tokens;

    fn drawn(name: &str, kind: Kind) -> Option<Color> {
        kit::record();
        let _ = tile("row-0", "row-0-icon".into(), name, kind, 22.0, 6.0, 14.0, &tokens::theme(false));
        kit::take().get("row-0-icon").and_then(|n| n.color)
    }

    #[test]
    fn a_row_draws_the_registry_icon_in_its_tint() {
        assert_eq!(drawn("Documents", Kind::Folder), Some(tint_color(Tint::Word, false)));
        assert_eq!(drawn("notes.md", Kind::Document), Some(tint_color(Tint::Markdown, false)));
        assert_eq!(drawn("song.flac", Kind::Document), Some(tint_color(Tint::Audio, false)));
        assert_eq!(drawn("deck.pptx", Kind::Document), Some(tint_color(Tint::PowerPoint, false)));
    }
}

/// Rows a PageUp / PageDown moves.
pub const PAGE: usize = 10;

/// The row PageUp / PageDown (`down`) lands on, from `at` (none: the first row), within `count` rows.
pub fn page_to(at: Option<usize>, count: usize, down: bool) -> usize {
    let at = at.unwrap_or(0);
    if down { (at + PAGE).min(count.saturating_sub(1)) } else { at.saturating_sub(PAGE) }
}

/// Type-ahead: for a typed letter or digit, the next row after `at` (wrapping, `at` last) whose name starts with it.
pub fn jump_to<'a>(names: impl Iterator<Item = &'a str>, at: Option<usize>, ev: &rune::KeyEvent) -> Option<usize> {
    let m = ev.mods;
    if m.cmd || m.ctrl || m.alt || m.logo {
        return None;
    }
    let rune::Key::Text(t) = &ev.key else { return None };
    let mut chars = t.chars();
    let c = chars.next().filter(|c| c.is_alphanumeric() && chars.next().is_none())?;
    let c = c.to_lowercase().next()?;
    let names: Vec<&str> = names.collect();
    let n = names.len();
    (1..=n)
        .map(|d| (at.map_or(0, |a| a + 1) + d - 1) % n.max(1))
        .find(|&i| names[i].chars().next().is_some_and(|f| f.to_lowercase().next() == Some(c)))
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use rune::{Key, KeyEvent, Mods};

    fn typed(c: &str) -> KeyEvent {
        KeyEvent { key: Key::Text(c.into()), mods: Mods::default() }
    }

    #[test]
    fn pages_stop_at_the_ends() {
        assert_eq!(page_to(Some(3), 100, true), 13);
        assert_eq!(page_to(Some(95), 100, true), 99);
        assert_eq!(page_to(Some(3), 100, false), 0);
        assert_eq!(page_to(None, 100, true), 10);
    }

    #[test]
    fn a_letter_jumps_to_the_next_name_and_wraps() {
        let names = ["Alpha", "Beta", "Bravo", "Cat"];
        assert_eq!(jump_to(names.into_iter(), Some(0), &typed("b")), Some(1));
        assert_eq!(jump_to(names.into_iter(), Some(1), &typed("B")), Some(2));
        assert_eq!(jump_to(names.into_iter(), Some(2), &typed("b")), Some(1));
        assert_eq!(jump_to(names.into_iter(), None, &typed("a")), Some(0));
        assert_eq!(jump_to(names.into_iter(), Some(0), &typed("z")), None);
        assert_eq!(jump_to(names.into_iter(), Some(0), &typed(" ")), None);
    }
}
