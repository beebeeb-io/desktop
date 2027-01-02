//! The settings kit of variant A (`design/desktop-settings-2026-12`, index.md "The grid" and "Text"): every page of
//! Settings is built from these, on one grid. The numbers are written once, in [`grid`].
//!
//! | Piece | Function | Keys it gives |
//! | --- | --- | --- |
//! | Page: the centred column, header with back button | `page(header, body, t)` | `set-main`, `set-col`, `set-h`, `set-title`, `set-sub`, `set-back` |
//! | Group: title, card of rows, note | `group(key, title, rows, note, t)` | `<key>`, `-title`, `-card`, `-note` |
//! | Row, exactly one [`End`] | `row(key, Row, t)` | `<key>`, `-icon`, `-text`, `-title`, `-desc`, `-end`, `-value`, `-arrow`, `-menu-at` |
//! | Summary card | `summary(key, Summary, t)` | `<key>`, `-symbol`, `-title`, `-line`, `-button` |
//! | Buttons under a card | `buttons_under(key, main, others, t)` | `<key>` |
//! | Notice above the first card | `notice(key, Notice, t)` | `<key>`, `-text`, `-action` |
//! | Loading shape | `skeleton(shape, t)` | `skeleton`, `skeleton-<g>-<r>` |
//! | Empty card | `empty_card(key, symbol, what, how, t)` | `<key>`, `-what`, `-how` |
//!
//! A row is `row-<page>-<slug>`, a group `group-<page>-<slug>`; set-00 and the search find them by these keys. A row
//! that does something (an arrow, a switch, a menu, a button) is ONE control: the row takes the press and the focus and
//! the end is its picture, so a page chains `.on_press(..)` on the row and there is never a second Tab stop.

// until the S2 page tasks use it (set-01 kit)
#![allow(dead_code)]

use crate::theme::icons_settings as ic;
use crate::theme::tokens::{radius, type_, Theme};
use crate::State;
use rune::{col, el, row as hrow, Align, Color, El, Icon, TextStyle};

use super::kit;
use super::settings_list::danger_ink;

/// The numbers of the grid, all in points (`spec-grid-A.png`). Nowhere else writes them.
pub mod grid {
    use rune::TextStyle;

    /// The settings sidebar.
    pub const SIDEBAR_W: f32 = 224.0;
    /// The one column: at most this wide, centred.
    pub const COLUMN_MAX: f32 = 720.0;
    /// Free space on each side of the column, at the smallest window.
    pub const COLUMN_FREE: f32 = 24.0;
    pub const PAGE_TOP: f32 = 28.0;
    pub const GROUP_GAP: f32 = 24.0;
    pub const TITLE_TO_CARD: f32 = 8.0;
    pub const CARD_TO_NOTE: f32 = 8.0;
    pub const PAGE_BOTTOM: f32 = 32.0;
    /// The header description wraps at this width (A-passkeys-empty-1440 breaks it in two; one line in A-activity-off is 521).
    pub const DESC_MAX: f32 = 560.0;
    /// The empty card's text block (`.empty span.s`: 52ch of 12 pt).
    pub const EMPTY_MAX: f32 = 380.0;
    /// Between the title and the description.
    pub const HEADER_GAP: f32 = 4.0;

    /// A row, left to right: 16 · icon 20 · 12 · text · 12 · control · 16.
    pub const ROW_PAD: f32 = 16.0;
    pub const ICON: f32 = 20.0;
    pub const ROW_GAP: f32 = 12.0;
    /// Where the text starts: 16 + 20 + 12.
    pub const TEXT_X: f32 = ROW_PAD + ICON + ROW_GAP;
    /// A value in front of an arrow: 8 space, the arrow 8 wide.
    pub const VALUE_GAP: f32 = 8.0;
    pub const ARROW_W: f32 = 8.0;
    pub const ROW_H: f32 = 52.0;
    pub const ROW_H_SHORT: f32 = 44.0;
    pub const DIVIDER_FROM: f32 = TEXT_X;
    pub const CARD_RADIUS: f32 = 10.0;
    /// A button or a menu; a menu is at least `MENU_MIN_W` wide.
    pub const CONTROL_H: f32 = 28.0;
    pub const MENU_MIN_W: f32 = 88.0;
    pub const SWITCH_W: f32 = 30.0;
    pub const SWITCH_H: f32 = 18.0;
    /// A field at the end of a row.
    pub const FIELD_W: f32 = 280.0;
    /// A narrow field at the end of a dialog's row ("Account password", `A-security-lock-password-1440`).
    pub const FIELD_W_NARROW: f32 = 180.0;
    /// The line between two rows: one whole point (the card's own ring stays a hairline).
    pub const DIVIDER_H: f32 = 1.0;
    /// A row's title line to its description line.
    pub const TITLE_TO_DESC: f32 = 2.0;
    /// Inside a menu: the text's distance from the left edge, and from the arrow at the right.
    pub const MENU_PAD: f32 = 12.0;
    pub const BUTTONS_BELOW: f32 = 12.0;
    pub const BUTTONS_GAP: f32 = 8.0;
    pub const SUMMARY_PAD: f32 = 16.0;
    pub const SYMBOL: f32 = 40.0;
    /// The back button before a sub-page's title.
    pub const BACK: f32 = 28.0;
    /// Group titles and notes sit at 16, in line with the icons.
    pub const GROUP_INSET: f32 = ROW_PAD;

    /// 22 / 700 / 28
    pub const PAGE_TITLE: TextStyle = TextStyle::new(22.0, 700.0).lh(28.0).tracking(-0.484);
    /// 13 / 400 / 17
    pub const PAGE_DESC: TextStyle = TextStyle::new(13.0, 400.0).lh(17.0);
    /// 17 / 600 / 22
    pub const SUMMARY_TITLE: TextStyle = TextStyle::new(17.0, 600.0).lh(22.0).tracking(-0.204);
    /// 13 / 600 / 17
    pub const GROUP_TITLE: TextStyle = TextStyle::new(13.0, 600.0).lh(17.0);
    /// 13 / 500 / 17
    pub const ROW_TITLE: TextStyle = TextStyle::new(13.0, 500.0).lh(17.0);
    /// 12 / 400 / 15, one line, no full stop
    pub const ROW_DESC: TextStyle = TextStyle::new(12.0, 400.0).lh(15.0);
    /// 13 / 400 / 17, `ink-3`
    pub const VALUE: TextStyle = TextStyle::new(13.0, 400.0).lh(17.0);
}

/// The arrow of a row that opens a page, drawn in a 16 box so that its visible edge is the box's right edge (the glyph
/// is drawn 3.75 left of it): an arrow cut to its visible edge ends at -16, the switches' edge above it.
static ARROW: Icon = Icon {
    name: "grid-arrow",
    view: 16.0,
    body: concat!(
        r#"<g fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round">"#,
        r#"<path d="M7.5 4.5 L11.1 8 L7.5 11.5"></path>"#,
        "</g>"
    ),
};
/// Where the arrow's drawing ends inside its 16 box (11.1 + half the stroke).
const ARROW_INK_RIGHT: f32 = 11.75;

/// A row's tone: red only for delete, sign out everywhere and turn off, in the last group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Danger,
}

/// What a row ends with: exactly one of these (index.md "What a row ends with").
pub enum End {
    /// Opens a page in the app, with the current value in front of it if there is one.
    Arrow(Option<String>),
    /// Opens the browser.
    External,
    /// Is on or off.
    Switch { on: bool, enabled: bool },
    /// Is a choice from a list; `menu_at` is the key of the anchor the open menu hangs from.
    Menu { choice: String, menu_at: String },
    /// Does something: a verb, and "…" after it when it asks first.
    Button { label: String, asks: bool },
    /// Asks you to type.
    Field(El),
    /// Asks you to type one short thing (a dialog's password): the field is 180 wide.
    FieldNarrow(El),
    /// Asks for a code: one box per digit.
    Code(El),
    /// A button of the page's own, the only part of the row that takes the press: for an answer that a press beside it
    /// must not give.
    OwnButton(El),
    /// Only tells you something.
    Value(String),
    /// The ⋯ menu (a passkey's rename and remove).
    More,
    /// Nothing at the end (a row whose words say it all).
    None,
}

pub struct Row {
    pub icon: &'static Icon,
    pub title: String,
    pub description: Option<String>,
    pub end: End,
    pub tone: Tone,
}

impl Row {
    pub fn new(icon: &'static Icon, title: impl Into<String>, end: End) -> Row {
        Row {
            icon,
            title: title.into(),
            description: None,
            end,
            tone: Tone::Normal,
        }
    }

    pub fn description(mut self, d: impl Into<String>) -> Row {
        self.description = Some(d.into());
        self
    }

    pub fn danger(mut self) -> Row {
        self.tone = Tone::Danger;
        self
    }
}

/// The back button before a sub-page's title; `go` takes the page up one level.
#[derive(Clone, Copy)]
pub struct Back {
    pub label: &'static str,
    pub go: fn(&mut State),
}

pub struct Header<'a> {
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub back: Option<Back>,
}

impl<'a> Header<'a> {
    pub fn new(title: &'a str) -> Header<'a> {
        Header {
            title,
            description: None,
            back: None,
        }
    }

    pub fn description(mut self, d: &'a str) -> Header<'a> {
        self.description = Some(d);
        self
    }

    pub fn back(mut self, back: Back) -> Header<'a> {
        self.back = Some(back);
        self
    }
}

/// The page: the ground, a scroll, and in it the one centred column (at most 720, at least 24 free each side) with
/// the header and the body 24 apart; 28 above the title, 32 below the last group.
pub fn page(header: Header<'_>, body: Vec<El>, t: &Theme) -> El {
    let mut title_row = hrow().key("set-title-row").gap(12.0).center_y();
    if let Some(back) = header.back {
        title_row = title_row.child(
            hrow()
                .key("set-back")
                .role("button")
                .label(format!("Back to {}", back.label))
                .w(grid::BACK)
                .h(grid::BACK)
                .center()
                .radius(radius::MD)
                .fill(t.well)
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .on_press(move |s: &mut State| (back.go)(s))
                .child(kit::glyph("set-back-icon", &ic::BACK, 16.0, t.text)),
        );
    }
    title_row = title_row.child(
        kit::label("set-title", header.title, grid::PAGE_TITLE, t.text)
            .role("heading")
            .level(1),
    );
    let mut head = col().key("set-h").w_full().gap(grid::HEADER_GAP).child(title_row);
    if let Some(d) = header.description {
        head = head.child(
            kit::label("set-sub", d, grid::PAGE_DESC, t.text_tertiary)
                .wrap()
                .w(balanced_w(d, grid::PAGE_DESC, grid::DESC_MAX)),
        );
    }
    let mut column = col()
        .key("set-col")
        .w_full()
        .max_w(grid::COLUMN_MAX)
        .min_w(0.0)
        .gap(grid::GROUP_GAP)
        .child(head);
    for child in body {
        column = column.child(child);
    }
    // The padding sits on a wrapper INSIDE the scroll: a scroll's own padding is not part of what it scrolls, so the
    // last card ended flush on the window's bottom edge.
    col()
        .key("set-main")
        .role("main")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(t.surface)
        .child(
            col()
                .key("set-scroll")
                .w_full()
                .h_full()
                .min_h(0.0)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("set-pad")
                        .w_full()
                        .items_center()
                        .px(grid::COLUMN_FREE)
                        .pt(grid::PAGE_TOP)
                        .pb(grid::PAGE_BOTTOM)
                        .child(column),
                ),
        )
}

/// The width of a wrapped text the frames draw with `text-wrap: balance`: `max` (one line) when the text, measured
/// by the toolkit's own text measure, fits on one line in `max`; else the narrowest width that keeps the lines the
/// text takes at `max`, so the greedy wrap lands on the balanced break.
fn balanced_w(text: &str, style: TextStyle, max: f32) -> f32 {
    use rune::text::measure;
    let (_, h_max) = measure(text, &[], style, Some(max));
    if h_max <= style.line_height * 1.5 {
        return max;
    }
    let (mut lo, mut hi) = (0.0_f32, max);
    while hi - lo > 0.25 {
        let mid = (lo + hi) / 2.0;
        if measure(text, &[], style, Some(mid)).1 > h_max + 0.5 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    hi.ceil().min(max)
}

fn card(key: String, t: &Theme) -> El {
    col()
        .key(key)
        .w_full()
        .radius(grid::CARD_RADIUS)
        .fill(t.card)
        .box_shadow(kit::ring(kit::HAIR, t.separator))
}

/// A group: the title at 16, 8 above the card, the card of rows with their dividers (from 48 to -16, none under the
/// last), and the note 8 under it.
pub fn group(key: &str, title: Option<&str>, rows: Vec<El>, note: Option<&str>, t: &Theme) -> El {
    let mut g = col().key(key.to_string()).w_full();
    if let Some(title) = title {
        g = g.child(
            el().key(format!("{key}-title-box"))
                .w_full()
                .px(grid::GROUP_INSET)
                .pb(grid::TITLE_TO_CARD)
                .child(
                    kit::label(format!("{key}-title"), title, grid::GROUP_TITLE, t.text)
                        .role("heading")
                        .level(2),
                ),
        );
    }
    let last = rows.len().saturating_sub(1);
    let mut body = card(format!("{key}-card"), t).role("group");
    if let Some(title) = title {
        body = body.label(title);
    }
    for (i, r) in rows.into_iter().enumerate() {
        // The hover and press fill of the first and last row follow the card's corners, so they never stick out past it.
        let r = match (i == 0, i == last) {
            (true, true) => r.corners([grid::CARD_RADIUS; 4]),
            (true, false) => r.corners([grid::CARD_RADIUS, grid::CARD_RADIUS, 0.0, 0.0]),
            (false, true) => r.corners([0.0, 0.0, grid::CARD_RADIUS, grid::CARD_RADIUS]),
            (false, false) => r,
        };
        if i == last {
            body = body.child(r);
        } else {
            body = body.child(
                col().key(format!("{key}-cell-{i}")).w_full().child(r).child(
                    el().key(format!("{key}-rule-{i}"))
                        .pin(Some(grid::DIVIDER_FROM), None, Some(grid::ROW_PAD), Some(0.0))
                        .h(grid::DIVIDER_H)
                        .fill(t.separator),
                ),
            );
        }
    }
    g = g.child(body);
    if let Some(note) = note {
        g = g.child(
            el().key(format!("{key}-note-box"))
                .w_full()
                .px(grid::GROUP_INSET)
                .pt(grid::CARD_TO_NOTE)
                .child(
                    kit::label(format!("{key}-note"), note, grid::ROW_DESC, t.text_tertiary)
                        .wrap()
                        .w_full(),
                ),
        );
    }
    g
}

/// The picture of a button or a menu: 28 high, raised a little off the card (dark: the raised `field` step, not the
/// page's own near-black). A menu has its words at the left and its caret at the right, 12 from each edge; a button
/// has its words in the middle.
fn control(key: String, words: String, caret: bool, min_w: f32, ink: rune::Color, t: &Theme) -> El {
    let label = kit::label(format!("{key}-label"), words, super::button::LABEL_MD, ink);
    let mut c = hrow()
        .key(key.clone())
        .h(grid::CONTROL_H)
        .min_w(min_w)
        .px(if caret { grid::MENU_PAD } else { 12.0 })
        .gap(6.0)
        .center_y()
        .radius(radius::MD)
        .fill(if t.dark { t.paper3 } else { t.paper })
        .box_shadow(kit::ring(1.0, t.card_border))
        .child(if caret { label.grow(1.0) } else { label });
    if !caret {
        c = c.justify_center();
    }
    if caret {
        c = c.child(kit::glyph(
            format!("{key}-caret"),
            &ic::CARET_DOWN,
            12.0,
            t.text_tertiary,
        ));
    }
    c
}

/// The end of a row, and what the row is as a control (role, whether it takes the press).
/// The label ink of a button end: red in a danger row (the Sync "Turn off…" frame), plain text otherwise.
pub(crate) fn button_ink(tone: Tone, t: &Theme) -> rune::Color {
    if tone == Tone::Danger {
        danger_ink(t)
    } else {
        t.text
    }
}

fn end_of(key: &str, end: End, tone: Tone, t: &Theme) -> (El, Option<&'static str>) {
    let end_key = format!("{key}-end");
    match end {
        End::Arrow(value) => {
            let mut e = hrow().key(end_key).gap(grid::VALUE_GAP).center_y();
            if let Some(v) = value {
                e = e.child(kit::label(format!("{key}-value"), v, grid::VALUE, t.text_tertiary).truncate());
            }
            let arrow = el().key(format!("{key}-arrow")).w(grid::ARROW_W).h(16.0).child(
                kit::glyph(format!("{key}-arrow-icon"), &ARROW, 16.0, t.text_tertiary)
                    .absolute(grid::ARROW_W - ARROW_INK_RIGHT, 0.0),
            );
            (e.child(arrow), Some("link"))
        }
        End::External => (
            hrow()
                .key(end_key)
                .child(kit::glyph(format!("{key}-ext"), &ic::EXTERNAL, 16.0, t.text)),
            Some("link"),
        ),
        End::Switch { on, enabled } => {
            let knob = el().key(format!("{key}-knob")).w(14.0).h(14.0).radius(7.0).fill(if on {
                t.accent_text_on
            } else {
                t.white
            });
            let mut track = hrow()
                .key(format!("{key}-track"))
                .w(grid::SWITCH_W)
                .h(grid::SWITCH_H)
                .px(2.0)
                .center_y()
                .radius(grid::SWITCH_H / 2.0)
                .fill(if on { t.accent } else { t.paper3 })
                .border(1.0, t.separator_strong)
                .border_layout();
            if on {
                track = track.justify_end();
            }
            let e = hrow().key(end_key).child(track.child(knob));
            (
                if enabled { e } else { e.opacity(0.5) },
                Some(if enabled { "switch" } else { "" }),
            )
        }
        End::Menu { choice, menu_at } => {
            let e = hrow()
                .key(end_key)
                .child(control(
                    format!("{key}-menu"),
                    choice,
                    true,
                    grid::MENU_MIN_W,
                    t.text,
                    t,
                ))
                // The open menu hangs from here: this is the control's whole rect, so a menu that has no room under
                // it and flips goes above the control with the same gap, never over it.
                .child(
                    el().key(menu_at)
                        .a11y_hidden()
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)),
                );
            (e, Some("combobox"))
        }
        End::Button { label, asks } => {
            let words = if asks { format!("{label}\u{2026}") } else { label };
            (
                hrow().key(end_key).child(control(
                    format!("{key}-button"),
                    words,
                    false,
                    0.0,
                    button_ink(tone, t),
                    t,
                )),
                Some("button"),
            )
        }
        End::Field(field) => (el().key(end_key).w(grid::FIELD_W).child(field), None),
        End::FieldNarrow(field) => (el().key(end_key).w(grid::FIELD_W_NARROW).child(field), None),
        End::OwnButton(button) => (hrow().key(end_key).child(button), None),
        End::Code(boxes) => (hrow().key(end_key).child(boxes), None),
        End::Value(v) => (
            hrow()
                .key(end_key)
                .child(kit::label(format!("{key}-value"), v, grid::VALUE, t.text_tertiary).selectable(true)),
            None,
        ),
        End::More => (
            hrow().key(end_key).child(
                hrow()
                    .key(format!("{key}-more"))
                    .w(grid::CONTROL_H)
                    .h(grid::CONTROL_H)
                    .center()
                    .radius(radius::MD)
                    .child(kit::label(
                        format!("{key}-more-dots"),
                        "\u{22EF}",
                        TextStyle::new(17.0, 600.0).lh(20.0),
                        t.text_secondary,
                    )),
            ),
            Some("button"),
        ),
        End::None => (hrow().key(end_key), None),
    }
}

/// One row: 16 · icon 20 · 12 · text · 12 · the end · 16, 52 high with a description, 44 without. A value in front of
/// an arrow ends at -32.
pub fn row(key: &str, r: Row, t: &Theme) -> El {
    let danger = r.tone == Tone::Danger;
    let ink = if danger { danger_ink(t) } else { t.text };
    let icon_ink = if danger { danger_ink(t) } else { t.text_secondary };
    // A field in the row makes it tall too (index.md: "52 with a description or a field").
    let h = if r.description.is_some() || matches!(r.end, End::Field(_) | End::FieldNarrow(_)) {
        grid::ROW_H
    } else {
        grid::ROW_H_SHORT
    };
    let (end, kind) = end_of(key, r.end, r.tone, t);
    let mut words = col()
        .key(format!("{key}-text"))
        .grow(1.0)
        .min_w(0.0)
        .gap(grid::TITLE_TO_DESC)
        .child(kit::label(format!("{key}-title"), r.title.clone(), grid::ROW_TITLE, ink).truncate());
    let mut name = r.title.clone();
    if let Some(d) = &r.description {
        words = words.child(kit::label(format!("{key}-desc"), d.clone(), grid::ROW_DESC, t.text_tertiary).truncate());
        name = format!("{name}, {d}");
    }
    let mut base = hrow()
        .key(key.to_string())
        .w_full()
        .h(h)
        .px(grid::ROW_PAD)
        .gap(grid::ROW_GAP)
        .center_y()
        .label(name)
        .child(
            el().key(format!("{key}-icon-box"))
                .w(grid::ICON)
                .h(grid::ICON)
                .center()
                .child(kit::glyph(format!("{key}-icon"), r.icon, grid::ICON, icon_ink)),
        )
        .child(words)
        .child(end);
    base = match kind {
        Some("") => base.role("switch").disabled(true),
        Some(role) => {
            let b = base
                .role(role)
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .focus_ring(super::focus::RING_WIDTH, super::focus::RING_OFFSET, t.accent_deep)
                .cursor(rune::Cursor::Pointer);
            // A switch is checked or not; the picture carries the state (the page knows it too).
            b
        }
        None => base.role("listitem"),
    };
    base
}

/// A summary card: a 40 symbol, a 17/600 title and a line, and a button at -16; full column width, 16 inside.
pub struct Summary {
    pub symbol: &'static Icon,
    pub title: String,
    pub line: String,
    pub button: Option<El>,
}

pub fn summary(key: &str, s: Summary, t: &Theme) -> El {
    let symbol = kit::glyph(format!("{key}-symbol"), s.symbol, grid::SYMBOL, t.text);
    summary_with_symbol(key, s, symbol, t)
}

/// [`summary`] with a symbol of the page's own drawing, 40 across (a progress ring with a mark inside): `s.symbol` is
/// not drawn.
pub fn summary_with_symbol(key: &str, s: Summary, symbol: El, t: &Theme) -> El {
    let c = card(key.to_string(), t).px(grid::SUMMARY_PAD).py(grid::SUMMARY_PAD);
    let mut row = hrow()
        .key(format!("{key}-row"))
        .w_full()
        .gap(14.0)
        .center_y()
        .child(symbol)
        .child(
            col()
                .key(format!("{key}-text"))
                .grow(1.0)
                .min_w(0.0)
                .child(kit::label(format!("{key}-title"), s.title, grid::SUMMARY_TITLE, t.text).truncate())
                .child(kit::label(format!("{key}-line"), s.line, grid::PAGE_DESC, t.text_secondary).truncate()),
        );
    if let Some(b) = s.button {
        // The button ends at the card's padding edge (the row's right edge), centred on the symbol+title row.
        row = row.child(
            el().key(format!("{key}-button"))
                .pin(None, Some(0.0), Some(0.0), Some(0.0))
                .center_y()
                .child(b),
        );
    }
    c.child(row)
}

/// Buttons under a card: 12 below it (the page's 24 between groups, taken back by 12), right-aligned, the main one
/// last on macOS and first on Windows.
pub fn buttons_under(key: &str, main: El, others: Vec<El>, _t: &Theme) -> El {
    let mut all = others;
    match super::skin::current() {
        super::skin::Skin::Mac => all.push(main),
        super::skin::Skin::Windows => all.insert(0, main),
    }
    let mut r = hrow()
        .key(key.to_string())
        .w_full()
        .justify_end()
        .gap(grid::BUTTONS_GAP)
        .mt(grid::BUTTONS_BELOW - grid::GROUP_GAP);
    for b in all {
        r = r.child(b);
    }
    r
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeTone {
    /// Offline: grey, the page stays readable.
    Grey,
    /// An error: the board's `red-bg` with a `red-border` line.
    Error,
    /// Done: a saved bundle, a cancelled deletion.
    Done,
}

pub struct Notice {
    pub tone: NoticeTone,
    pub text: String,
    pub action: Option<El>,
}

/// A notice above the first card.
pub fn notice(key: &str, n: Notice, t: &Theme) -> El {
    let (fill, line, ink): (Color, Color, Color) = match n.tone {
        NoticeTone::Grey => (t.selection, t.separator, t.text),
        NoticeTone::Error => (
            t.red.alpha(0.08),
            t.red.alpha(0.30),
            crate::theme::tokens::red_text(t.dark),
        ),
        NoticeTone::Done => (t.green_bg, t.green.alpha(0.30), t.text),
    };
    let mut r = hrow()
        .key(key.to_string())
        .w_full()
        .min_h(grid::ROW_H_SHORT)
        .px(grid::ROW_PAD)
        .py(10.0)
        .gap(grid::ROW_GAP)
        .center_y()
        .radius(grid::CARD_RADIUS)
        .fill(fill)
        .box_shadow(kit::ring(kit::HAIR, line))
        .role("status")
        .child(
            kit::label(format!("{key}-text"), n.text, type_::LIST_ITEM, ink)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        );
    if let Some(a) = n.action {
        r = r.child(el().key(format!("{key}-action")).child(a));
    }
    r
}

/// One group of the loading shape: a title bar and `rows` rows.
#[derive(Clone, Copy)]
pub struct SkelGroup {
    pub title: bool,
    pub rows: usize,
}

/// The widths of the two text bars of a loading row, in the order the frames repeat them, and of the bar at its end.
const SKEL_BARS: [(f32, f32); 4] = [(200.0, 305.0), (152.0, 258.0), (234.0, 340.0), (176.0, 222.0)];
const SKEL_END_W: f32 = 56.0;

/// The page's own shape in grey, while it loads. The page draws the title at once (`page`).
pub fn skeleton(shape: &[SkelGroup], t: &Theme) -> El {
    let bar = |key: String, w: f32, h: f32| el().key(key).w(w).h(h).radius(h / 2.0).fill(t.paper3);
    let mut s = col()
        .key("skeleton")
        .w_full()
        .gap(grid::GROUP_GAP)
        .role("progressbar")
        .label("Loading");
    for (g, group) in shape.iter().enumerate() {
        let mut c = col().key(format!("skeleton-{g}")).w_full();
        if group.title {
            c = c.child(
                el().key(format!("skeleton-{g}-title"))
                    .w_full()
                    .px(grid::GROUP_INSET)
                    .pb(grid::TITLE_TO_CARD)
                    .child(bar(format!("skeleton-{g}-title-bar"), 120.0, 12.0)),
            );
        }
        let mut body = card(format!("skeleton-{g}-card"), t);
        for r in 0..group.rows {
            // The frames' bar lengths run on in a pattern from card to card (A-previews-loading-1440).
            let (wa, wb) = SKEL_BARS[(g.saturating_sub(1) + r) % SKEL_BARS.len()];
            if r > 0 {
                body = body.child(
                    el().key(format!("skeleton-{g}-rule-{}", r - 1))
                        .w_full()
                        .h(grid::DIVIDER_H)
                        .pl(grid::DIVIDER_FROM)
                        .pr(grid::ROW_PAD)
                        .child(el().w_full().h(grid::DIVIDER_H).fill(t.separator)),
                );
            }
            body = body.child(
                hrow()
                    .key(format!("skeleton-{g}-{r}"))
                    .w_full()
                    .h(grid::ROW_H)
                    .px(grid::ROW_PAD)
                    .gap(grid::ROW_GAP)
                    .center_y()
                    .child(bar(format!("skeleton-{g}-{r}-icon"), grid::ICON, grid::ICON).radius(5.0))
                    .child(
                        col()
                            .grow(1.0)
                            .gap(6.0)
                            .child(bar(format!("skeleton-{g}-{r}-a"), wa, 10.0))
                            .child(bar(format!("skeleton-{g}-{r}-b"), wb, 8.0)),
                    )
                    .child(bar(format!("skeleton-{g}-{r}-end"), SKEL_END_W, 10.0)),
            );
        }
        s = s.child(c.child(body));
    }
    s
}

/// An empty card: a symbol, what is missing, and how it gets filled.
pub fn empty_card(key: &str, symbol: &'static Icon, what: &str, how: &str, t: &Theme) -> El {
    card(key.to_string(), t)
        .items_center()
        .py(32.0)
        .px(24.0)
        .gap(8.0)
        .child(
            // The symbol sits in a 40 tile (the frames), the glyph 16 inside it.
            el().key(format!("{key}-tile"))
                .w(40.0)
                .h(40.0)
                .radius(radius::MD)
                .fill(if t.dark { t.paper3 } else { t.well })
                .center()
                .child(kit::glyph(format!("{key}-symbol"), symbol, 16.0, t.text)),
        )
        .child(
            kit::label(format!("{key}-what"), what, grid::ROW_TITLE, t.text)
                .wrap()
                .w_full()
                .align(Align::Center),
        )
        .child(
            kit::label(format!("{key}-how"), how, grid::ROW_DESC, t.text_tertiary)
                .wrap()
                .w(balanced_w(how, grid::ROW_DESC, grid::EMPTY_MAX))
                .align(Align::Center),
        )
}

/// A scene that does nothing: the filler of [`join_scenes`]'s array before it is filled.
pub fn no_scene(_: &mut State) {}

/// One const list of scenes from several (a lane's board frames and its pages' scene files), so no page task touches
/// a lane's `mod.rs`: `join_scenes!(BOARD, scenes::general::SCENES, ..)`.
#[macro_export]
macro_rules! join_scenes {
    ($($list:expr),+ $(,)?) => {{
        const LEN: usize = 0 $(+ $list.len())+;
        const OUT: [$crate::ui::gate::Scene<$crate::State>; LEN] = {
            let mut out: [$crate::ui::gate::Scene<$crate::State>; LEN] = [("", $crate::ui::settings_grid::no_scene); LEN];
            let mut at = 0;
            $(
                let mut i = 0;
                while i < $list.len() {
                    out[at] = $list[i];
                    at += 1;
                    i += 1;
                }
            )+
            let _ = at;
            out
        };
        &OUT
    }};
}

#[cfg(test)]
#[path = "settings_grid_tests.rs"]
mod tests;
