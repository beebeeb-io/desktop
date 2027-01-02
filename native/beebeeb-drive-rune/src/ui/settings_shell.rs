#![allow(dead_code)] // set-23 deletes this old kit
//! Settings inside the main window (`.mk-set`): the scaffold every settings pane shares.
//!
//! The board (DW-0701, DESIGN §5.4): settings is a STATE of the main window, never a window
//! of its own. The caption stays; the Drive sidebar gives way to the settings sidebar (Back
//! to Drive, the sections, a foot note) and the content area to one pane, a 540 pt column
//! on the ground colour.
//!
//! | Piece | Function | Keys it gives |
//! | --- | --- | --- |
//! | Sidebar item | `nav_item(label, icon, icon_size, on, t)` | `<label>-row`, `<label>-icon`, `<label>` |
//! | Sidebar heading | `nav_title(text, t)` | `side-title-<slug>` |
//! | Sidebar | `sidebar(back, sections, foot, t)` | `sidebar`, `side-foot-box`, `side-foot` |
//! | The whole settings sidebar of variant A (back, search, account head, 6 rows), one Tab stop | `app_sidebar(selected, head, search, go, t)` | `sidebar`, `settings-search`, `settings-account-head`, `<label>-row` |
//! | Pane | `pane(children, t)` | `set-main`, `set-col` |
//! | Way back to the parent pane | `crumb(label, t, back)` | `crumb-row`, `crumb-icon`, `crumb` |
//! | Pane heading | `heading(title, sub, t)` | `set-title`, `set-sub` |
//!
//! Nothing here knows which panes exist or what a press does: a frame attaches `.on_press`.

use crate::theme::tokens::{radius, type_, Theme};
use rune::{col, el, row, Color, El, Icon, KeyEvent, TextEdit, TextStyle, Transition};

use super::kit;
use crate::shell::app::{Screen, SettingsPage, SettingsPane};
use crate::theme::icons_settings as ic;
use crate::State;

/// The settings sidebar is 224 pt wide on the board (the Drive sidebar is 220).
pub const SIDEBAR_W: f32 = 224.0;
/// A pane's column (`.mk-set-col`): at least this wide.
pub const COLUMN_W: f32 = 540.0;
/// A pane never shows more card columns than this, however wide the window is.
pub const MAX_COLUMNS: usize = 2;
/// A card is never narrower than this: n columns need room for n of them and the gaps between.
pub const CARD_MIN_W: f32 = 420.0;
/// The gap between a pane's children, in both directions.
pub const FLOW_GAP: f32 = 14.0;
/// A pane's content is never wider than this, however wide the window is (two cards of ~513 pt).
pub const CONTENT_MAX_W: f32 = 1040.0;
/// Inside a card: the side padding of a header or a footnote, and the vertical padding of each.
pub const CARD_PAD_X: f32 = 14.0;
pub const CARD_PAD_Y: f32 = 10.0;

/// A card's header (its section title) inside the card, above the rows. Key: `list-<N>-title`.
pub fn card_header(index: usize, title: &str, t: &Theme) -> El {
    el().key(format!("list-{index}-title-box"))
        .w_full()
        .px(CARD_PAD_X)
        .pt(CARD_PAD_Y)
        .pb(4.0)
        .child(kit::label(
            format!("list-{index}-title"),
            title,
            super::settings_list::LIST_TITLE,
            t.text_tertiary,
        ))
}

thread_local! {
    /// How many full-width lead pieces (a crumb, a heading) were built since the last pane:
    /// those stay above the cards instead of flowing with them.
    static LEAD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A lead piece (crumb, heading) was built: the next pane keeps it full width.
pub fn mark_lead() {
    LEAD.with(|l| l.set((l.get() + 1).min(2)));
}

/// Two cards share a row only if the shorter is at least this share of the taller's height.
pub const PAIR_MIN_RATIO: f32 = 0.6;

/// Two paired cards split only below this share (between it and [`PAIR_MIN_RATIO`] the last layout stays).
pub const SPLIT_BELOW_RATIO: f32 = 0.5;

/// What one layout of a pane's flow decided, kept for the next one (the memory of [`full_rows`]).
#[derive(Clone, Debug, Default, PartialEq)]
struct Rows {
    /// How many columns the flow had.
    columns: usize,
    /// Which flow children took a full row.
    full: Vec<bool>,
    /// For a child that shared its row with the next one until the heights they had there split them: what is known
    /// of the two since ([`Apart`]). `None` for every other child.
    apart: Vec<Option<Apart>>,
}

/// Two neighbours that shared a row and were split by the heights they had there.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Apart {
    /// The heights the two had side by side: the ones that split them.
    beside: (f32, f32),
    /// The heights the two have on rows of their own, once a layout has put them there.
    alone: Option<(f32, f32)>,
}

thread_local! {
    /// What the last layout decided (the hysteresis of [`full_rows`]).
    static LAST_ROWS: std::cell::RefCell<Rows> = std::cell::RefCell::new(Rows::default());
}

/// Which flow children take a full row, from the heights each had in the last layout (`None`: not
/// laid out yet, taken as a match). Greedy in order: i and i+1 share a row when the shorter is at
/// least [`PAIR_MIN_RATIO`] of the taller, else i takes a full row. A child left without a neighbour
/// (the last one, or the only one) takes a full row too. With one column nothing needs a full row.
fn full_rows(heights: &[Option<f32>], columns: usize) -> Vec<bool> {
    let prev = LAST_ROWS.with(|l| l.borrow().clone());
    let rows = full_rows_from(heights, columns, &prev);
    let full = rows.full.clone();
    LAST_ROWS.with(|l| *l.borrow_mut() = rows);
    full
}

/// [`full_rows`] with the last layout's answer: a pair splits below [`SPLIT_BELOW_RATIO`] and pairs again only at
/// [`PAIR_MIN_RATIO`] or more; between the two, what the last layout did stays (no flip per layout).
///
/// The heights are those of the last layout, so they belong to what that layout did: a card of words is higher beside
/// a neighbour than on a row of its own. Two that were split by their heights side by side are therefore not put back
/// by their heights apart (those would pair them, the pair's heights would split them, at every layout): they stay
/// apart until one of the two heights changes, and are then judged afresh.
fn full_rows_from(heights: &[Option<f32>], columns: usize, prev: &Rows) -> Rows {
    let mut rows = Rows {
        columns,
        full: vec![false; heights.len()],
        apart: vec![None; heights.len()],
    };
    if columns < 2 {
        return rows;
    }
    // Who shared a row with the child after it in the last layout: the pairs are made in order, as below.
    let mut shared = vec![false; heights.len()];
    let mut k = 0;
    while prev.columns >= 2 && k + 1 < prev.full.len().min(heights.len()) {
        if prev.full[k] {
            k += 1;
        } else {
            shared[k] = true;
            k += 2;
        }
    }
    let was_full = |k: usize| prev.columns >= 2 && prev.full.get(k) == Some(&true);
    let mut i = 0;
    while i < heights.len() {
        if i + 1 < heights.len() {
            let close = match (heights[i], heights[i + 1]) {
                (Some(a), Some(b)) => {
                    let (lo, hi) = (a.min(b), a.max(b));
                    let these = |seen: (f32, f32)| (seen.0 - a).abs() < 0.5 && (seen.1 - b).abs() < 0.5;
                    let split = prev
                        .apart
                        .get(i)
                        .copied()
                        .flatten()
                        .filter(|_| was_full(i) && was_full(i + 1));
                    match split {
                        // No layout since the split: the heights are still the ones that split them.
                        Some(apart) if these(apart.beside) => {
                            rows.apart[i] = Some(apart);
                            false
                        }
                        // The first heights on rows of their own, or the same ones again: nothing new is known.
                        Some(apart) if apart.alone.is_none_or(these) => {
                            rows.apart[i] = Some(Apart {
                                alone: Some((a, b)),
                                ..apart
                            });
                            false
                        }
                        // One of the two changed, or the two were never split from a shared row.
                        _ => {
                            let paired = |k: usize| prev.full.get(k) == Some(&false);
                            let close = lo >= PAIR_MIN_RATIO * hi
                                || (lo >= SPLIT_BELOW_RATIO * hi && paired(i) && paired(i + 1));
                            if !close && shared[i] {
                                rows.apart[i] = Some(Apart {
                                    beside: (a, b),
                                    alone: None,
                                });
                            }
                            close
                        }
                    }
                }
                _ => true,
            };
            if close {
                i += 2;
                continue;
            }
        }
        rows.full[i] = true;
        i += 1;
    }
    rows
}

/// The least width of a flow item in a column `column_w` wide: [`CARD_MIN_W`], and in a column
/// with room for more than [`MAX_COLUMNS`] of those, just over a share of one more (in 16 pt
/// steps, so a resize does not rebuild the pane at every point), so no more than
/// [`MAX_COLUMNS`] fit side by side.
fn item_min_w(column_w: f32) -> f32 {
    let over = MAX_COLUMNS as f32 + 1.0;
    if column_w < over * CARD_MIN_W + (over - 1.0) * FLOW_GAP {
        return CARD_MIN_W;
    }
    ((column_w / over / 16.0).floor() + 1.0) * 16.0
}

/// A pane's column: the lead pieces (crumb, heading) stacked full width, then the rest in a
/// row that wraps. The column takes the whole content width. Each flowing child sits in an
/// item at least [`CARD_MIN_W`] wide that grows, so the row holds as many items side by side as
/// fit (854 pt: two; wider stays two) and never more than [`MAX_COLUMNS`]
/// ([`item_min_w`], from the column's width in the last layout).
/// Every item is one column wide, also alone in the last row: empty items after the last
/// card take the columns it would otherwise stretch over.
/// Order and whole children are kept. `min_w` is the column's floor (`COLUMN_W`).
pub fn flow(children: Vec<El>, min_w: f32) -> El {
    let lead = LEAD.with(|l| l.replace(0)).min(children.len());
    // What the width decides, not the width: a window being resized has another one in every frame, and the pane is only
    // built again where a decision changes.
    let item_w = rune::memo::layout_with("set-col", |r| item_min_w(r[2])).unwrap_or(CARD_MIN_W);
    let two = rune::memo::layout_with("set-col", |r| r[2] >= 2.0 * CARD_MIN_W + FLOW_GAP) == Some(true);
    let mut column = col()
        .key("set-col")
        .w_full()
        .min_w(min_w)
        .max_w(CONTENT_MAX_W)
        .gap(FLOW_GAP);
    // The gap between rows is each card item's bottom padding, taken back once under the last
    // row: a row of only empty items is then 0 pt high and adds nothing.
    let mut cards = row()
        .key("set-flow")
        .w_full()
        .flex_wrap()
        .items_start()
        .gaps(0.0, FLOW_GAP)
        .mb(-FLOW_GAP);
    let item = |key: String| col().key(key).min_w(item_w).grow(1.0);
    // Heights from the last layout decide who shares a row: a card much taller than its neighbour
    // takes a full row, so no empty space is left beside a short card.
    let heights: Vec<Option<f32>> = (0..children.len().saturating_sub(lead))
        .map(|k| rune::memo::layout_with(&format!("set-item-{k}"), |r| (r[3] - FLOW_GAP).max(0.0)))
        .collect();
    let full = full_rows(&heights, if two { 2 } else { 1 });
    // The width itself is only a card's that takes a whole row.
    let column_w = full.contains(&true).then(|| rune::memo::layout_with("set-col", |r| r[2])).flatten();
    for (i, child) in children.into_iter().enumerate() {
        if i < lead {
            column = column.child(child);
        } else {
            let k = i - lead;
            let mut it = item(format!("set-item-{k}")).pb(FLOW_GAP).child(child.w_full());
            if full[k] {
                // A min width of the whole column puts the item alone on its line (a grown item's width is its minimum).
                it = it.w_full().min_w(column_w.unwrap_or(item_w));
            }
            cards = cards.child(it);
        }
    }
    for i in 0..MAX_COLUMNS - 1 {
        cards = cards.child(item(format!("set-fill-{i}")).h(0.0));
    }
    column.child(cards)
}

/// 22px/650 on a 28px line, tracked -0.022em: a pane's title (`.t-large` at the desktop scale).
pub const PANE_TITLE: TextStyle = TextStyle::new(22.0, 650.0).lh(28.0).tracking(-0.484);
/// 12px/400 on a 15px line: a pane's or a card's second line (`.t-sub`).
pub const SUB: TextStyle = TextStyle::new(12.0, 400.0).lh(15.0);

/// `a-b-c` from any text, as `scripts/keymap.js` slugs a heading.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// A sidebar item's words: the board's 13 / 500, drawn at 450. Rune's text comes out a step heavier than the board's
/// (the same 500 looks bolder next to it), so the sidebar, where the reviewer measured it, asks for a little less.
pub const NAV_ITEM: TextStyle = TextStyle::new(13.0, 450.0).lh(17.0);

/// One item of the settings sidebar (`.mk-side-item`): a 28 pt row, selected in the neutral
/// selection tint. A link: it shows another pane. Keys: `<label>-row`, `<label>-icon`, `<label>`.
pub fn nav_item(label: &str, ic: &'static Icon, icon_size: f32, on: bool, t: &Theme) -> El {
    row()
        .key(format!("{label}-row"))
        .role("link")
        .label(label)
        .h(28.0)
        .px(9.0)
        .gap(9.0)
        .center_y()
        .radius(radius::CONTROL)
        .fill(if on { t.selection } else { Color::TRANSPARENT })
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .child(kit::glyph(
            format!("{label}-icon"),
            ic,
            icon_size,
            if on { t.text } else { t.text_tertiary },
        ))
        .child(
            kit::label(
                label,
                label,
                NAV_ITEM,
                if on { t.text } else { t.text_secondary },
            )
            .grow(1.0)
            .truncate(),
        )
}

/// A heading over a group of sidebar items (`.mk-side-title`), drawn in capitals.
/// Key: `side-title-<slug>`.
// until the S2 page tasks use it (set-01 kit)
#[allow(dead_code)]
pub fn nav_title(text: &str, t: &Theme) -> El {
    el().key(format!("side-title-box-{}", slug(text)))
        .px(10.0)
        .pb(3.0)
        .child(kit::label(
            format!("side-title-{}", slug(text)),
            text.to_uppercase(),
            type_::SECTION_LABEL,
            t.text_tertiary,
        ))
}

/// The settings sidebar (`.mk-side` inside `.mk-set`): the way back on top, the titled
/// groups of items, and a foot note under a hairline.
// until the S2 page tasks use it (set-01 kit)
#[allow(dead_code)]
pub fn sidebar(back: El, sections: Vec<(&str, Vec<El>)>, foot: &str, t: &Theme) -> El {
    let mut nav = col()
        .key("settings-nav")
        .role("navigation")
        .label("Settings sections")
        .gap(12.0)
        .grow(1.0)
        .min_h(0.0);
    for (title, items) in sections {
        let mut group = col()
            .key(format!("side-sec-{}", slug(title)))
            .role("group")
            .label(title)
            .gap(1.0)
            .child(nav_title(title, t));
        for item in items {
            group = group.child(item);
        }
        nav = nav.child(group);
    }
    col()
        .key("sidebar")
        .w(SIDEBAR_W)
        .h_full()
        .fill(t.sidebar_bg)
        .border_sides([0.0, kit::HAIR, 0.0, 0.0], t.separator)
        .border_layout()
        .gap(12.0)
        .pt(12.0)
        .px(10.0)
        .pb(10.0)
        .child(back)
        .child(nav)
        .child(
            col()
                .key("side-foot-box")
                .items_start()
                .pt(10.0)
                .px(6.0)
                .border_sides([kit::HAIR, 0.0, 0.0, 0.0], t.separator)
                .border_layout()
                .child(kit::label("side-foot", foot, type_::CAPTION, t.text_tertiary).wrap()),
        )
}

/// A pane (`.mk-set-main` > `.mk-set-col`): the ground, 22 pt above and 30 pt beside a
/// column (540 pt on the board, wider with the window) whose children sit 14 pt apart. A pane taller than the window scrolls
/// (the board draws those frames taller than the window "so the whole section shows").
pub fn pane(children: Vec<El>, t: &Theme) -> El {
    let column = flow(children, COLUMN_W);
    col()
        .key("set-main")
        .role("main")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(t.surface)
        .py(22.0)
        .px(30.0)
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .child(column)
}

/// The way back to the pane this one opened from, above the heading ("‹ General").
/// A link; `back` is what a press does (on the link itself: the element that takes the
/// focus is the one that takes the press). Keys: `crumb-row`, `crumb-icon`, `crumb`.
pub fn crumb<S: 'static>(label: &str, t: &Theme, back: impl Fn(&mut S) + 'static) -> El {
    mark_lead();
    row().key("crumb-line").child(
        row()
            .key("crumb-row")
            .role("link")
            .label(format!("Back to {label}"))
            .gap(4.0)
            .center_y()
            .radius(radius::SM)
            .hover(t.hover)
            .press(t.press)
            .focusable(true)
            .on_press(back)
            .child(kit::glyph(
                "crumb-icon",
                &crate::theme::icons_settings::BACK,
                13.0,
                t.text_tertiary,
            ))
            .child(kit::label("crumb", label, SUB, t.text_tertiary)),
    )
}

/// A pane's heading (`.mk-set-h`): the title, and a second line where the board has one.
/// Keys: `set-title`, `set-sub`.
pub fn heading(title: &str, sub: Option<&str>, t: &Theme) -> El {
    mark_lead();
    let mut h = col().key("set-h").items_start().gap(3.0).child(
        kit::label("set-title", title, PANE_TITLE, t.text)
            .role("heading")
            .level(1)
            .w_full(),
    );
    if let Some(sub) = sub {
        // `max-width: 60ch`: sixty zeros of Inter at 12 px.
        h = h.child(kit::label("set-sub", sub, SUB, t.text_tertiary).wrap().w(454.22));
    }
    h
}

/// Where a sidebar item leads: the frame it shows. The frame lane owns what a press does.
pub type Go = fn(&mut State, &'static str);

/// The board frame each page opens (`go` is called with it).
pub fn frame_of(page: SettingsPage) -> &'static str {
    match page {
        SettingsPage::Account => "DW-A51",
        SettingsPage::Security => "DW-A52",
        SettingsPage::General => "DW-0701",
        SettingsPage::Notifications => "DW-0750",
        SettingsPage::Sync => "DW-0746",
        SettingsPage::Storage => "DW-0712",
        SettingsPage::Backups => "DW-0737",
    }
}

/// The frame of "Back to Drive".
pub const DRIVE_FRAME: &str = "DW-0401";

/// The account head at the top of the sidebar; it opens Account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountHead {
    pub initials: String,
    pub name: String,
    pub email: String,
}

/// The search field of the sidebar. `text` and `focused` say what it shows; `edit` is the one place the typing lives
/// (`SettingsUi::search`), which the field edits.
pub struct SearchField<'a> {
    pub text: String,
    pub focused: bool,
    pub edit: &'a TextEdit,
}

impl<'a> SearchField<'a> {
    pub fn of(edit: &'a TextEdit) -> SearchField<'a> {
        SearchField {
            text: edit.text.clone(),
            focused: edit.focused,
            edit,
        }
    }
}

/// The search field's text, which `⌘F` focuses and Esc clears.
pub fn search_edit(s: &mut State) -> &mut TextEdit {
    &mut s.settings.search
}

/// What shows under the search field while something is typed: the pages that hold what the words name.
pub struct SearchResults;

/// What each page and its sub-pages hold, by their rows' names and the words people use for them. Lowercase, one per
/// `|`. A row that is renamed, added or gone is changed here too.
fn holds(page: SettingsPage) -> &'static str {
    match page {
        SettingsPage::Account => {
            "name|sign-in email|plan|subscription|export my data|privacy|sign out of drive|log out|delete your beebeeb \
             account|email|sign out|delete account|remove account"
        }
        SettingsPage::Security => {
            "password|two-factor authentication|2fa|authenticator|backup codes|passkeys|windows hello|touch id|sign-in \
             activity|devices and sessions|approve a sign-in|sign in a new device|lock beebeeb|app lock|screen \
             capture|master key|recovery phrase|recovery|12 words|twelve words|sessions|signed-in devices"
        }
        SettingsPage::General => {
            "theme|appearance|dark|light|open beebeeb when you log in|startup|check for updates|version|release \
             channel|beta|release notes|about beebeeb|licences|source code|terms and privacy policy|help and report a \
             problem|guide|diagnostics|support bundle|log file|update"
        }
        SettingsPage::Notifications => "allow notifications|recent notifications|alerts|sync finished",
        SettingsPage::Sync => {
            "available offline|downloaded files|free up space|bandwidth|upload limit|download limit|speed|metered \
             connections|pause|resume|restart syncing|repair|file explorer|finder|turn off|offline|onedrive|disk \
             space"
        }
        SettingsPage::Storage => {
            "what uses your space|storage insights|largest files|storage location|trash|thumbnails|photo previews|plan"
        }
        SettingsPage::Backups => {
            "desktop|documents|pictures|folders|other devices|skipped folders|backup|onedrive|moved folder"
        }
    }
}

impl SearchResults {
    /// The pages the typed words name, in the sidebar's order.
    pub fn of(text: &str) -> Vec<SettingsPage> {
        let needle = text.trim().to_lowercase();
        SettingsPage::ALL
            .into_iter()
            .filter(|p| p.label().to_lowercase().contains(&needle) || holds(*p).split('|').any(|row| row.contains(&needle)))
            .collect()
    }
}

/// The key combination that focuses the search field: ⌘F on macOS, Ctrl+F elsewhere (Rune's `cmd` is both).
pub fn focus_search_key(ev: &KeyEvent) -> bool {
    ev.is_command('f') && !ev.mods.shift && !ev.mods.alt
}

/// A settings lane's keyboard, first: ⌘F / Ctrl+F focus the search field. `true`: taken.
pub fn search_key(s: &mut State, ev: &KeyEvent) -> bool {
    if focus_search_key(ev) {
        let edit = search_edit(s);
        edit.focused = true;
        let len = edit.text.len();
        edit.set_selection(0, len);
        return true;
    }
    false
}

/// Esc: up one level (a sub-page to its page, a typed search to nothing), then back to Drive. Always taken in settings.
pub fn esc_up(s: &mut State) -> bool {
    {
        let edit = search_edit(s);
        if !edit.text.is_empty() {
            // Typed words go first: Esc clears them and stays.
            *edit = TextEdit::new("");
            return true;
        }
        // An empty field that holds the focus only lets go of it, then Esc goes up.
        edit.focused = false;
    }
    let Screen::Settings(pane) = s.shell.app.screen() else {
        return false;
    };
    let inside = match SettingsPage::of(pane) {
        SettingsPage::Account | SettingsPage::Security => crate::frames::account::up_inside(s),
        SettingsPage::Backups => crate::frames::backups::up_inside(s),
        _ => crate::frames::settings::up_inside(s),
    };
    if inside || up_route(s, pane) {
        return true;
    }
    crate::frames::settings::go(s, DRIVE_FRAME);
    true
}

/// Tells the route machine how deep the open page is, so that its Esc leaves it to the page while there is a level above
/// (`AppMachine::set_settings_depth`). Each settings lane calls it from its poll.
pub fn report_depth(s: &mut State) {
    let depth = match s.shell.app.screen() {
        Screen::Settings(pane) => {
            let route_sub = SettingsPage::of(pane).pane() != pane;
            let inside = match SettingsPage::of(pane) {
                SettingsPage::Account | SettingsPage::Security => crate::frames::account::deeper(s),
                SettingsPage::Backups => crate::frames::backups::deeper(s),
                _ => crate::frames::settings::deeper(s),
            };
            u8::from(route_sub || inside)
        }
        _ => 0,
    };
    s.shell.app.set_settings_depth(depth);
}

/// A route that is a sub-page of another page's route (Devices and sessions of Security, Bandwidth of Sync, Thumbnails
/// and previews of Storage) goes up to that route.
fn up_route(s: &mut State, pane: SettingsPane) -> bool {
    let parent = SettingsPage::of(pane).pane();
    if parent == pane {
        return false;
    }
    s.settings.reset();
    crate::shell::host::dispatch(s, crate::shell::app::Event::OpenSettings(parent));
    true
}

/// The sub-page slide: `depth_from` and `depth_to` count the levels (0 a page, 1 a sub-page). 200 ms from the right
/// going down, from the left going up, none when the depth is the same; Rune plays no slide under Reduce Motion.
// until the S2 page tasks use it (set-01 kit)
#[allow(dead_code)]
pub fn slide(depth_from: usize, depth_to: usize) -> Option<Transition> {
    use rune::Edge;
    match depth_to.cmp(&depth_from) {
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some(Transition::move_edge(Edge::Trailing)),
        std::cmp::Ordering::Less => Some(Transition::move_edge(Edge::Leading)),
    }
}

/// The search field (`.mk-search`): 28 high, a magnifier, "Search settings", the shortcut hint at the right. Return opens
/// the first page the words name, as a press on it does.
fn search_box(search: SearchField<'_>, go: Go, t: &Theme) -> El {
    let ring = if search.focused { t.accent_deep } else { t.separator };
    let mut field = row()
        .key("settings-search")
        .role("search")
        .w_full()
        .h(28.0)
        .px(9.0)
        .gap(7.0)
        .center_y()
        .radius(radius::CONTROL)
        // The recessed field (`--kit-field`: #f4f1ed light, #231e18 dark), as the board's search is.
        .fill(t.field)
        .box_shadow(kit::ring(if search.focused { 1.0 } else { kit::HAIR }, ring))
        .child(kit::glyph("settings-search-icon", &crate::theme::icons::SEARCH, 15.0, t.text_tertiary));
    let input = rune::text_input(search.edit, type_::SEARCH)
        .key("settings-search-input")
        .label("Search settings")
        .single_line()
        .color(t.text)
        .caret(t.accent_deep, t.accent.alpha(0.30))
        .on_edit(|s: &mut State| search_edit(s))
        .on_submit(move |s: &mut State, _: &mut rune::Tx| {
            let words = search_edit(s).text.trim().to_string();
            if let Some(page) = SearchResults::of(&words).first().filter(|_| !words.is_empty()) {
                go(s, frame_of(*page));
            }
        })
        .grow(1.0)
        .min_w(0.0);
    let mut main = row().key("settings-search-main").grow(1.0).min_w(0.0).h_full().center_y();
    if search.text.is_empty() {
        main = main.child(
            kit::label("settings-search-placeholder", "Search settings", type_::SEARCH, t.text_tertiary)
                .pin(Some(0.0), None, None, None)
                .a11y_hidden(),
        );
    }
    field = field.child(main.child(input));
    if search.text.is_empty() {
        field = field.child(kit::label(
            "settings-search-hint",
            super::skin::current().search_hint(),
            type_::KBD,
            t.text_tertiary,
        ));
    }
    field
}

/// The account head (`.mk-set-acct`): initials on the tint, the name, the email. Opens Account; lit while Account is
/// the page shown.
fn account_head(head: AccountHead, on: bool, go: Go, t: &Theme) -> El {
    // The name, then the email under it. Without a name (the account has none, or it is the email itself) the email
    // stands once, as the name's line.
    let name = head.name.trim();
    let nameless = name.is_empty() || name.eq_ignore_ascii_case(head.email.trim());
    let mut words = col().key("settings-account-words").grow(1.0).min_w(0.0);
    if nameless {
        let who = if head.email.is_empty() { head.name.clone() } else { head.email.clone() };
        words = words.child(kit::label("settings-account-name", who, type_::LABEL, t.text).truncate());
    } else {
        words = words
            .child(kit::label("settings-account-name", head.name.clone(), type_::LABEL, t.text).truncate())
            .child(
                kit::label("settings-account-email", head.email.clone(), TextStyle::new(12.0, 400.0).lh(15.0), t.text_tertiary)
                    .truncate(),
            );
    }
    row()
        .key("settings-account-head")
        .role("link")
        .label(format!("Account, {}", head.name))
        .w_full()
        .h(52.0)
        .px(9.0)
        .gap(10.0)
        .center_y()
        .radius(radius::LG)
        .fill(if on { t.selection } else { Color::TRANSPARENT })
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .child(kit::avatar(
            "settings-account-avatar",
            &head.initials,
            36.0,
            crate::theme::tokens::account_avatar_tint(),
            if on { t.selection } else { t.sidebar_bg },
            t,
        ))
        .child(words)
        .on_press(move |s: &mut State| go(s, frame_of(SettingsPage::Account)))
}

/// The whole settings sidebar of variant A: Back to Drive, the search field, the account head, then the six rows in
/// three groups (separated by space, without labels). `selected` lights its row (Account lights the head); a sub-page
/// lights its parent page (`SettingsPage::of`). `go` is called with the board frame a press shows.
pub fn app_sidebar(selected: SettingsPage, head: AccountHead, search: SearchField<'_>, go: Go, t: &Theme) -> El {
    let back = roving_item(nav_item("Back to Drive", &ic::BACK, 15.0, false, t), false, t)
        .shortcut_hint("Esc")
        .on_press(move |s: &mut State| go(s, DRIVE_FRAME));
    let item = |page: SettingsPage| {
        let on = selected == page;
        roving_item(nav_item(page.label(), page.icon(), 16.0, on, t), on, t)
            .on_press(move |s: &mut State| go(s, frame_of(page)))
    };
    let mut nav = col()
        .key("settings-nav")
        .role("navigation")
        .label("Settings pages")
        .gap(14.0)
        .grow(1.0)
        .min_h(0.0);
    if search.text.trim().is_empty() {
        for (g, pages) in SettingsPage::GROUPS.iter().enumerate() {
            let mut group = col().key(format!("side-group-{g}")).role("group").gap(1.0);
            for page in pages.iter() {
                group = group.child(item(*page));
            }
            nav = nav.child(group);
        }
    } else {
        let mut list = col().key("side-search-results").role("group").label("Search results").gap(1.0);
        let found = SearchResults::of(&search.text);
        if found.is_empty() {
            list = list.child(kit::label("side-search-none", "No results", type_::LIST_ITEM, t.text_tertiary).px(10.0));
        }
        for page in found {
            list = list.child(item(page));
        }
        nav = nav.child(list);
    }
    let on_account = selected == SettingsPage::Account;
    col()
        .key("sidebar")
        .w(SIDEBAR_W)
        .h_full()
        .fill(t.sidebar_bg)
        .border_sides([0.0, kit::HAIR, 0.0, 0.0], t.separator)
        .border_layout()
        .pt(12.0)
        .px(10.0)
        .pb(10.0)
        .child(back)
        .child(el().h(8.0))
        .child(search_box(search, go, t))
        .child(el().h(12.0))
        .child(account_head(head, on_account, go, t))
        .child(el().h(14.0))
        .child(nav)
        // One Tab stop (Tab lands on the selected item, else Back to Drive): Up/Down/Home/End
        // move, typing a name's first letters goes to it (Rune's list focus group).
        .role("list")
        .label("Settings sidebar")
        .focus_group()
}

/// An item of the roving sidebar: the group's Tab stop when `on`, and the shared ring (a list's
/// items draw none of their own) so the keyboard's place shows on an unselected item.
fn roving_item(item: El, on: bool, t: &Theme) -> El {
    super::focus::apply(item.focus_selected(on), t.accent_deep)
}

#[cfg(test)]
mod pairing_hysteresis_tests {
    use super::*;

    fn pair(ratio: f32) -> [Option<f32>; 2] {
        [Some(100.0 * ratio), Some(100.0)]
    }

    #[test]
    fn a_pair_splits_below_half_and_pairs_again_only_at_sixty_percent() {
        let mut rows = full_rows_from(&pair(0.55), 2, &Rows::default());
        assert_eq!(rows.full, [true, true], "first layout in the band: split");
        rows = full_rows_from(&pair(0.6), 2, &rows);
        assert_eq!(rows.full, [false, false], "paired at 0.6");
        rows = full_rows_from(&pair(0.55), 2, &rows);
        assert_eq!(rows.full, [false, false], "stays paired in the band");
        rows = full_rows_from(&pair(0.49), 2, &rows);
        assert_eq!(rows.full, [true, true], "splits below 0.5");
        rows = full_rows_from(&pair(0.55), 2, &rows);
        assert_eq!(rows.full, [true, true], "stays split in the band");
    }

    /// Fix-all 2, item 13: the heights that split a pair are the ones the two had side by side; the heights they
    /// have on rows of their own (a card of words is lower when it is wider) do not put them back, layout after layout.
    #[test]
    fn a_pair_split_by_its_heights_side_by_side_is_not_put_back_by_its_heights_apart() {
        let (beside, alone) = ([Some(167.0), Some(73.6)], [Some(92.0), Some(73.6)]);
        let mut rows = full_rows_from(&[None, None], 2, &Rows::default());
        assert_eq!(rows.full, [false, false], "no heights yet: taken as a match");
        rows = full_rows_from(&beside, 2, &rows);
        assert_eq!(rows.full, [true, true], "73.6 beside 167: split");
        // The view can run again before the layout does: the heights are still the ones that split them.
        rows = full_rows_from(&beside, 2, &rows);
        assert_eq!(rows.full, [true, true], "the same heights again: still split");
        for layout in 0..6 {
            rows = full_rows_from(&alone, 2, &rows);
            assert_eq!(
                rows.full,
                [true, true],
                "73.6 under 92 would pair, but those are heights apart ({layout})"
            );
        }
    }

    /// The two go back together when one of them changed (its content did, or the window's width): the heights are
    /// then judged as on any first layout.
    #[test]
    fn a_split_pair_is_judged_afresh_when_a_height_changed() {
        let mut rows = full_rows_from(&[None, None], 2, &Rows::default());
        for heights in [
            [Some(167.0), Some(73.6)],
            [Some(92.0), Some(73.6)],
            [Some(92.0), Some(73.6)],
        ] {
            rows = full_rows_from(&heights, 2, &rows);
        }
        assert_eq!(rows.full, [true, true]);
        rows = full_rows_from(&[Some(92.0), Some(90.0)], 2, &rows);
        assert_eq!(rows.full, [false, false], "the second card grew: together again");
        assert_eq!(rows.apart, [None, None], "and nothing is remembered of the split");
    }

    /// Only a pair that shared a row is held apart: two neighbours that never did (here the last layout had one
    /// column) pair by their heights at once, as they always have.
    #[test]
    fn neighbours_that_never_shared_a_row_pair_by_their_heights() {
        let one_column = full_rows_from(&pair(0.4), 1, &Rows::default());
        assert_eq!(one_column.full, [false, false], "one column: nothing needs a full row");
        let mut rows = full_rows_from(&pair(0.4), 2, &one_column);
        assert_eq!(rows.full, [true, true], "40 beside 100: rows of their own");
        assert_eq!(rows.apart, [None, None], "they were not side by side: nothing is held");
        rows = full_rows_from(&pair(0.7), 2, &rows);
        assert_eq!(rows.full, [false, false], "70 beside 100: together");
    }
}

#[cfg(test)]
mod sidebar_icon_tests {
    use super::*;

    #[test]
    fn no_sidebar_entry_uses_a_chevron_and_each_has_its_own_icon() {
        let mut names = Vec::new();
        for page in SettingsPage::ALL {
            assert!(!page.icon().name.contains("chev"), "{} shows a chevron", page.label());
            names.push(page.icon().name);
        }
        names.sort();
        names.dedup();
        assert_eq!(names.len(), SettingsPage::ALL.len());
    }

    #[test]
    fn six_rows_in_three_groups_and_account_is_the_head() {
        let rows: Vec<_> = SettingsPage::GROUPS.iter().flat_map(|g| g.iter()).collect();
        assert_eq!(rows.len(), 6);
        assert!(!rows.contains(&&SettingsPage::Account));
    }

    #[test]
    fn every_route_belongs_to_a_page() {
        use SettingsPane as P;
        assert_eq!(SettingsPage::of(P::DevicesAndSessions), SettingsPage::Security);
        assert_eq!(SettingsPage::of(P::Bandwidth), SettingsPage::Sync);
        assert_eq!(SettingsPage::of(P::ThumbnailsAndPreviews), SettingsPage::Storage);
        for pane in P::ALL {
            assert_eq!(SettingsPage::of(SettingsPage::of(pane).pane()), SettingsPage::of(pane));
        }
    }
}

#[cfg(test)]
mod settings_flow_tests {
    use super::*;
    use crate::theme::tokens::theme;
    use crate::ui::settings_card;
    use rune::{Cx, Env, Runtime};

    /// A pane of a heading and five cards beside the sidebar.
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let t = theme(false);
        let mut kids = vec![heading("Title", Some("A line under it."), &t)];
        for i in 0..5 {
            kids.push(settings_card::card(i, &t).child(settings_card::head(i, &format!("Card {i}"), &t)));
        }
        row()
            .key("root")
            .w_full()
            .h_full()
            .child(el().w(SIDEBAR_W).h_full())
            .child(pane(kids, &t))
    }

    fn at(content: f32) -> Runtime<()> {
        let env = Env {
            system_dark: false,
            scale: 2.0,
        };
        let mut rt = Runtime::new((), view, (SIDEBAR_W + content, 900.0), env);
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        rt
    }

    fn rect<S>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .unwrap_or_else(|| panic!("no element keyed {key}"))
            .rect
    }

    /// (column width, cards side by side in the first row) for a window whose content area is
    /// `content` wide.
    fn shape(content: f32) -> (f32, usize) {
        let rt = at(content);
        let col = rect(&rt, "set-col");
        let top = rect(&rt, "card-0")[1];
        let mut beside = 0;
        for i in 0..5 {
            let c = rect(&rt, &format!("card-{i}"));
            assert!(
                c[0] >= col[0] - 0.5 && c[0] + c[2] <= col[0] + col[2] + 0.5,
                "card {i} sticks out of the column at {content}"
            );
            assert!(c[2] >= CARD_MIN_W - 0.5, "card {i} is {} wide at {content}", c[2]);
            let h = rect(&rt, &format!("card-{i}-head"));
            assert!(
                h[0] + h[2] <= c[0] + c[2] + 0.5 && h[1] + h[3] <= c[1] + c[3] + 0.5,
                "card {i} is cut at {content}"
            );
            if (c[1] - top).abs() < 0.5 {
                beside += 1;
            }
        }
        (col[2], beside)
    }

    #[test]
    fn narrow_window_keeps_the_540_column() {
        let (w, cols) = shape(600.0);
        assert!(
            (COLUMN_W..=600.0 - 60.0 + 0.5).contains(&w) || (w - COLUMN_W).abs() < 0.5,
            "column {w}"
        );
        assert_eq!(cols, 1);
        let (w, cols) = shape(540.0 + 60.0);
        assert!((w - 540.0).abs() < 0.5, "column {w}");
        assert_eq!(cols, 1);
    }

    #[test]
    fn column_fills_the_window_up_to_two_cards() {
        let need = |n: usize| n as f32 * CARD_MIN_W + (n - 1) as f32 * FLOW_GAP;
        // content area = window - sidebar; 30 pt either side
        let room = |window: f32| (window - SIDEBAR_W - 60.0).min(CONTENT_MAX_W);
        // Just under and at the room n cards need.
        for n in 2..=MAX_COLUMNS {
            assert_eq!(shape(need(n) + 60.0 - 2.0).1, n - 1);
            assert_eq!(shape(need(n) + 60.0).1, n);
        }
        // Two cards fit from 914 pt of room on; wider stays two, never three, and the column is as wide as the
        // room up to CONTENT_MAX_W (the owner 12-03: at most 2 cards wide).
        for (window, want) in [
            (1000.0, 1),
            (1400.0, 2),
            (1600.0, 2),
            (2010.0, 2),
            (2440.0, 2),
            (2500.0, 2),
            (3400.0, 2),
            (5000.0, 2),
        ] {
            let (w, cols) = shape(window - SIDEBAR_W);
            assert!(
                (w - room(window)).abs() < 0.5,
                "{window}: column {w}, room {}",
                room(window)
            );
            assert_eq!(cols, want, "{window}: columns");
        }
    }

    #[test]
    fn every_card_is_one_column_wide() {
        for window in [1000.0_f32, 1400.0, 1600.0, 2010.0, 2500.0, 3400.0] {
            let rt = at(window - SIDEBAR_W);
            let col = rect(&rt, "set-col");
            // The lone fifth takes a full row (a_lone_last_card_takes_a_full_row): the pairs are the first four.
            let cards: Vec<[f32; 4]> = (0..4).map(|i| rect(&rt, &format!("card-{i}"))).collect();
            let cols = cards.iter().filter(|c| (c[1] - cards[0][1]).abs() < 0.5).count();
            let one = (col[2] - (cols - 1) as f32 * FLOW_GAP) / cols as f32;
            for (i, c) in cards.iter().enumerate() {
                assert!(
                    (c[2] - one).abs() < 0.5,
                    "{window}: card {i} is {} wide, a column is {one}",
                    c[2]
                );
            }
            // The first row reaches the column's right edge.
            let right = cards[cols - 1][0] + cards[cols - 1][2];
            assert!(
                (right - (col[0] + col[2])).abs() < 0.5,
                "{window}: the row ends at {right}"
            );
        }
    }

    /// Five cards in two columns leave the fifth alone in the last row: it takes the full row (no half-width card with
    /// empty space beside it).
    #[test]
    fn a_lone_last_card_takes_a_full_row() {
        for window in [1400.0_f32, 1600.0, 2500.0, 3400.0] {
            let rt = at(window - SIDEBAR_W);
            let (col, first, last) = (rect(&rt, "set-col"), rect(&rt, "card-0"), rect(&rt, "card-4"));
            assert!(last[1] > first[1] + 0.5, "{window}: the last card is in a later row");
            assert!(
                (last[0] - col[0]).abs() < 0.5 && (last[2] - col[2]).abs() < 0.5,
                "{window}: last card {last:?}"
            );
        }
    }

    /// The empty items add no height: the flow ends 0 pt under its last card, at every width.
    #[test]
    fn empty_items_add_no_height() {
        for window in [1000.0_f32, 1400.0, 1600.0, 2500.0, 3400.0] {
            let rt = at(window - SIDEBAR_W);
            let col = rect(&rt, "set-col");
            let bottom = (0..5)
                .map(|i| rect(&rt, &format!("card-{i}")))
                .map(|c| c[1] + c[3])
                .fold(f32::MIN, f32::max);
            assert!(
                (col[1] + col[3] - bottom).abs() < 0.5,
                "{window}: column ends at {}, cards at {bottom}",
                col[1] + col[3]
            );
        }
    }

    /// A pane of one card: it has no neighbour, so it takes the full row.
    #[test]
    fn a_single_card_takes_the_full_row() {
        fn one(_: &(), _: &mut Cx<()>) -> El {
            let t = theme(false);
            let kids = vec![
                heading("Title", None, &t),
                settings_card::card(0, &t).child(settings_card::head(0, "Card", &t)),
            ];
            row()
                .key("root")
                .w_full()
                .h_full()
                .child(el().w(SIDEBAR_W).h_full())
                .child(pane(kids, &t))
        }
        let mut rt = Runtime::new(
            (),
            one,
            (2500.0, 900.0),
            Env {
                system_dark: false,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        let col = rect(&rt, "set-col")[2];
        assert!((col - CONTENT_MAX_W).abs() < 0.5, "column {col}");
        assert!(
            (rect(&rt, "card-0")[2] - col).abs() < 0.5,
            "card {}, the column is {col}",
            rect(&rt, "card-0")[2]
        );
    }

    /// Not a check: prints how long a switch to each settings pane takes to build and lay out
    /// (a full-screen 16" window; no window, no paint), and the frame after it.
    #[test]
    #[ignore = "timing read-out: cargo test settings_shell -- --ignored --nocapture"]
    fn pane_build_times() {
        let env = Env {
            system_dark: false,
            scale: 2.0,
        };
        let mut state = crate::init();
        crate::frames::settings::go(&mut state, "DW-0701");
        let mut rt = Runtime::new(state, crate::view, (1728.0, 1080.0), env);
        rt.frame(0.0);
        // Twice round: the first visit of a pane also shapes its text for the first time.
        for round in ["first", "again"] {
            for frame in [
                "DW-0751", "DW-0750", "DW-0791", "DW-0788", "DW-0746", "DW-0712", "DW-0783", "DW-0785", "DW-0790",
                "DW-0744", "DM-18", "DW-A51", "DW-A52", "DW-A55", "DW-0737", "DW-0701",
            ] {
                let start = std::time::Instant::now();
                rt.update(|s, _| crate::frames::settings::go(s, frame));
                rt.frame(16.0);
                let switch = start.elapsed();
                let start = std::time::Instant::now();
                rt.frame(16.0);
                let title = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some("set-title"))
                    .is_some();
                println!(
                    "{round} {frame} switch={switch:.1?} next={:.1?} elements={} pane={title}",
                    start.elapsed(),
                    rt.elements().len()
                );
            }
        }
    }

    /// No two cards overlap, and no row starts more than one row gap under the one above it.
    #[test]
    fn rows_do_not_overlap_or_leave_gaps() {
        for window in [700.0_f32, 1000.0, 1280.0, 1400.0, 2560.0] {
            let rt = at(window - SIDEBAR_W);
            let cards: Vec<[f32; 4]> = (0..5).map(|i| rect(&rt, &format!("card-{i}"))).collect();
            for (i, a) in cards.iter().enumerate() {
                for b in &cards[i + 1..] {
                    let apart = a[0] + a[2] <= b[0] + 0.5
                        || b[0] + b[2] <= a[0] + 0.5
                        || a[1] + a[3] <= b[1] + 0.5
                        || b[1] + b[3] <= a[1] + 0.5;
                    assert!(apart, "{window}: cards overlap {a:?} {b:?}");
                }
            }
            // Each row's top is its predecessor row's bottom plus the gap, whatever the cards' heights.
            let mut tops: Vec<f32> = cards.iter().map(|c| c[1]).collect();
            tops.dedup_by(|a, b| (*a - *b).abs() < 0.5);
            for top in tops.iter().skip(1) {
                let above = cards
                    .iter()
                    .filter(|c| c[1] + 0.5 < *top)
                    .map(|c| c[1] + c[3])
                    .fold(f32::MIN, f32::max);
                assert!(
                    (top - above - FLOW_GAP).abs() < 0.5,
                    "{window}: row at {top}, the row above ends at {above}"
                );
            }
        }
    }

    /// A pane of cards with these content heights, in a window with `content` of room beside the sidebar.
    fn tall(heights: Vec<f32>, content: f32) -> Runtime<Vec<f32>> {
        #[allow(clippy::ptr_arg)]
        fn v(h: &Vec<f32>, _: &mut Cx<Vec<f32>>) -> El {
            let t = theme(false);
            let mut kids = vec![heading("Title", None, &t)];
            for (i, h) in h.iter().enumerate() {
                kids.push(settings_card::card(i, &t).child(el().h(*h)));
            }
            row()
                .key("root")
                .w_full()
                .h_full()
                .child(el().w(SIDEBAR_W).h_full())
                .child(pane(kids, &t))
        }
        let env = Env {
            system_dark: false,
            scale: 2.0,
        };
        let mut rt = Runtime::new(heights, v, (SIDEBAR_W + content, 1400.0), env);
        for _ in 0..3 {
            rt.frame(0.0);
            rt.settle_all();
        }
        rt
    }

    /// Two cards share a row only if the shorter is at least 60 % of the taller; a card much taller than its
    /// neighbour takes a full row, in order. No row leaves an empty area beside a card taller than the row gap
    /// plus 40 % of the taller card.
    #[test]
    fn short_and_tall_cards_do_not_share_a_row() {
        let sets: [Vec<f32>; 3] = [
            vec![40.0, 300.0, 100.0, 90.0, 120.0],
            vec![60.0, 60.0, 400.0, 400.0, 30.0, 300.0],
            vec![300.0, 40.0, 40.0, 300.0],
        ];
        for window in [1280.0_f32, 2560.0] {
            for heights in &sets {
                let rt = tall(heights.clone(), window - SIDEBAR_W);
                let cards: Vec<[f32; 4]> = (0..heights.len()).map(|i| rect(&rt, &format!("card-{i}"))).collect();
                let col = rect(&rt, "set-col");
                for (i, a) in cards.iter().enumerate() {
                    for b in &cards[i + 1..] {
                        if (a[1] - b[1]).abs() < 0.5 {
                            let (lo, hi) = (a[3].min(b[3]), a[3].max(b[3]));
                            assert!(
                                lo >= SPLIT_BELOW_RATIO * hi - 0.5,
                                "{window} {heights:?}: {lo} beside {hi}"
                            );
                            assert!(
                                hi - lo <= FLOW_GAP + 0.4 * hi,
                                "{window} {heights:?}: empty area beside a card"
                            );
                        }
                    }
                    let alone = cards.iter().filter(|c| (c[1] - a[1]).abs() < 0.5).count() == 1;
                    let tall_alone = alone && a[3] > 60.0;
                    if tall_alone {
                        // A card with a row to itself is a full row.
                        assert!(
                            (a[2] - col[2]).abs() < 0.5,
                            "{window} {heights:?}: card {i} alone, {} wide",
                            a[2]
                        );
                    }
                }
                let tops: Vec<f32> = cards.iter().map(|c| c[1]).collect();
                assert!(tops.windows(2).all(|w| w[1] >= w[0] - 0.5), "{window}: order kept");
            }
        }
        // 40 / 300 / 100 / 90 / 120: 0 and 1 each take a row, 2 and 3 share one.
        let rt = tall(sets[0].clone(), 1280.0 - SIDEBAR_W);
        let top = |i: usize| rect(&rt, &format!("card-{i}"))[1];
        assert!(top(1) > top(0) + 1.0 && top(2) > top(1) + 1.0);
        assert!((top(2) - top(3)).abs() < 0.5, "100 and 90 share a row");
    }

    /// What a card of [`cards`] holds: words that wrap (so it is lower when it is wider), or a box this high.
    #[derive(Clone, Copy)]
    enum Holds {
        Words,
        High(f32),
    }

    thread_local! {
        /// How often the view of [`cards`] ran on this thread.
        static BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// A pane of cards beside the sidebar, in a window with `content` of room beside it.
    fn cards(holds: Vec<Holds>, content: f32) -> Runtime<Vec<Holds>> {
        #[allow(clippy::ptr_arg)]
        fn v(holds: &Vec<Holds>, _: &mut Cx<Vec<Holds>>) -> El {
            BUILDS.with(|b| b.set(b.get() + 1));
            let t = theme(false);
            let mut kids = vec![heading("Title", None, &t)];
            for (i, holds) in holds.iter().enumerate() {
                kids.push(
                    settings_card::card(i, &t).child(match holds {
                        Holds::Words => kit::label(format!("words-{i}"), "word ".repeat(120), SUB, t.text)
                            .wrap()
                            .w_full(),
                        Holds::High(h) => el().h(*h),
                    }),
                );
            }
            row()
                .key("root")
                .w_full()
                .h_full()
                .child(el().w(SIDEBAR_W).h_full())
                .child(pane(kids, &t))
        }
        let env = Env {
            system_dark: false,
            scale: 2.0,
        };
        Runtime::new(holds, v, (SIDEBAR_W + content, 1400.0), env)
    }

    /// Fix-all 2, item 13 (seen in the real app: Diagnostics changed its layout every 2 seconds, with the Export
    /// button under the pointer one moment and gone the next). A card of words is higher beside a neighbour than on
    /// a row of its own. With a neighbour too low for it side by side and high enough for it alone, the heights of
    /// each layout said the opposite of the layout they came from. The two split once and then stay as they are.
    #[test]
    fn a_card_of_words_and_its_neighbour_do_not_change_places_at_every_layout() {
        let content = 1280.0 - SIDEBAR_W;
        let step = |rt: &mut Runtime<Vec<Holds>>| {
            rt.frame(0.0);
            rt.settle_all();
        };
        let settled = |holds: Vec<Holds>| {
            let mut rt = cards(holds, content);
            for _ in 0..4 {
                step(&mut rt);
            }
            rt
        };
        // The words beside a card as high as they are, and on a row of their own above a low one.
        let beside = rect(&settled(vec![Holds::Words, Holds::Words]), "card-0")[3];
        let apart = settled(vec![Holds::Words, Holds::High(1.0)]);
        let (alone, around) = (rect(&apart, "card-0")[3], rect(&apart, "card-1")[3] - 1.0);
        assert!(
            beside > 1.6 * alone,
            "the words are much higher in half the width: {beside} beside a card, {alone} alone"
        );
        // A neighbour too low for the words side by side, and high enough for them alone.
        let second = 0.8 * alone;
        assert!(second < SPLIT_BELOW_RATIO * beside && second >= PAIR_MIN_RATIO * alone);

        let mut rt = cards(vec![Holds::Words, Holds::High(second - around)], content);
        let (mut together, mut builds) = (Vec::new(), Vec::new());
        for _ in 0..12 {
            let before = BUILDS.with(std::cell::Cell::get);
            step(&mut rt);
            builds.push(BUILDS.with(std::cell::Cell::get) - before);
            together.push((rect(&rt, "card-0")[1] - rect(&rt, "card-1")[1]).abs() < 0.5);
        }
        let last = &together[4..];
        assert!(
            last.iter().all(|t| *t == last[0]),
            "the two change places from one layout to the next (true: side by side): {together:?}"
        );
        assert!(
            !last[0],
            "the neighbour is too low for the words side by side: rows of their own"
        );
        // And the pane is built no more often than one with nothing to decide (a flip builds it again and again).
        let mut calm = settled(vec![Holds::Words, Holds::Words]);
        let before = BUILDS.with(std::cell::Cell::get);
        step(&mut calm);
        let calm = BUILDS.with(std::cell::Cell::get) - before;
        assert!(
            builds[4..].iter().all(|n| *n == calm),
            "nothing changes any more, so each frame builds the pane {calm} time(s): {builds:?}"
        );
    }

    #[test]
    fn cards_keep_their_order() {
        let rt = at(2500.0 - SIDEBAR_W);
        let mut last = (f32::MIN, f32::MIN);
        for i in 0..5 {
            let c = rect(&rt, &format!("card-{i}"));
            assert!(c[1] > last.0 - 0.5);
            last = (c[1], c[0]);
        }
        let h = rect(&rt, "set-h");
        assert!(
            rect(&rt, "card-0")[1] >= h[1] + h[3],
            "the heading stays above the cards"
        );
    }
}

/// The sidebar and its keys, scripted as a person would use them (the VM lane's three checks, headless).
#[cfg(test)]
mod sidebar_keys_tests {
    use crate::frames::settings::Pane;
    use crate::shell::app::Screen;
    use crate::shell::host;
    use crate::{State, init, view};
    use rune::{Env, Key, KeyEvent, Mods, Runtime};

    fn window() -> Runtime<State> {
        let mut state = init();
        assert!(crate::frames::settings::scene("A-general", &mut state));
        let env = Env { system_dark: false, scale: 2.0 };
        let mut rt = Runtime::new(state, view, (1440.0, 900.0), env);
        rt.on_key = Some(host::on_key);
        rt.poll = Some(host::poll);
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        rt
    }

    fn key(rt: &mut Runtime<State>, key: Key, cmd: bool) {
        rt.key(KeyEvent { key, mods: Mods { cmd, ..Mods::default() } });
        rt.settle_all();
        rt.frame(0.0);
    }

    fn has(rt: &Runtime<State>, key: &str) -> bool {
        rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key) && !e.exiting)
    }

    #[test]
    fn six_rows_and_the_account_head_and_no_foot() {
        let rt = window();
        for page in crate::shell::app::SettingsPage::ALL {
            let row = format!("{}-row", page.label());
            assert_eq!(has(&rt, &row), page != crate::shell::app::SettingsPage::Account, "{row}");
        }
        assert!(has(&rt, "settings-account-head"));
        assert!(has(&rt, "settings-search"));
        assert!(!has(&rt, "side-foot"), "the old foot is gone");
    }

    #[test]
    fn cmd_f_focuses_the_search_field() {
        let mut rt = window();
        assert!(!rt.state.settings.search.focused);
        key(&mut rt, Key::Command('f'), true);
        assert!(rt.state.settings.search.focused);
    }

    #[test]
    fn esc_goes_up_one_level_then_back_to_drive() {
        let mut rt = window();
        rt.update(|s, _| s.settings.show(Pane::About));
        rt.settle_all();
        rt.frame(0.0);
        key(&mut rt, Key::Escape, false);
        assert_eq!(rt.state.settings.pane, Pane::General, "up from About to General");
        assert!(matches!(rt.state.shell.app.screen(), Screen::Settings(_)));
        key(&mut rt, Key::Escape, false);
        assert!(matches!(rt.state.shell.app.screen(), Screen::Drive(_)), "then back to Drive");
    }
}
