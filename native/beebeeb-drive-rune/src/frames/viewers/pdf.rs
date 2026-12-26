//! A PDF (DW-1505, DW-1506): the page thumbnails in a column, the page on grey, zoom and Find in
//! the toolbar; the find bar under the toolbar with the matches marked on the page (neutral, the
//! current one darker; never Amber, task 2321).
//!
//! The page's pixels are the source's (rendered on this PC from the decrypted file). A source
//! with no picture of a page gets a blank page, never a sample.

use rune::{col, el, row, text_input, Color, El, SurfaceFit, TextStyle};

use super::chrome::{Dot, Head, Status};
use super::media::{FIND_KEY, ZOOMS};
use super::source::{PdfDoc, Picture};
use super::{details, media_icons, style, ui, Intent, Ui};
use crate::theme::scale;
use crate::theme::tokens::{type_, Theme};
use crate::ui::button::{button, keys, ButtonState, Size, Variant};
use crate::ui::kit;
use crate::ui::toolbar::{tool_button, ToolState};
use crate::State;

/// What a page says while its picture is being rendered on this PC.
pub const PAGE_RENDERING: &str = "Rendering this page\u{2026}";
/// What a page says when it could not be rendered.
pub const PAGE_FAILED: &str = "This page can't be shown here. Open the PDF in your PDF app to see it.";
/// What the status line says of a page whose picture lacks text: the PDF names a font it does not carry.
pub const PAGE_LACKS_TEXT: &str = "Some text on this page may be missing: the PDF does not include its font";

/// The page at 100 %: 420 points wide (the board's `MPage`).
const PAGE_W: f32 = 420.0;
/// The zoom at which a page is fitted to the view; above or below it the page is PAGE_W points wide times the zoom.
const FIT_ZOOM: u32 = 100;
/// The zoom's figure: mono 11px on 17px.
const ZOOM: TextStyle = crate::theme::scale::text::MONO_SM;

fn with_ui(act: impl Fn(&mut Ui) + 'static) -> impl Fn(&mut State) + 'static {
    move |s: &mut State| {
        if let Some(ui) = ui(s) {
            act(ui);
        }
    }
}

/// The line under the path: "Page 2 of 6 · 2.3 MB".
pub fn head(ui: &Ui, doc: &PdfDoc) -> Head {
    Head {
        facts: Some(format!("Page {} of {} \u{00B7} {}", ui.media.page, doc.pages, doc.size)),
        unsaved: false,
    }
}

/// The status line. A page that is shown without some of its text says so here, in place of the key hint.
pub fn status(ui: &Ui) -> Status {
    let lacks_text = ui.page_state(ui.media.page) == super::source::PageState::LacksText;
    Status {
        dot: if lacks_text { Dot::Warn } else { Dot::Green },
        text: details::DECRYPTED_HERE.into(),
        details: if lacks_text {
            PAGE_LACKS_TEXT
        } else {
            "Space for Preview"
        }
        .into(),
    }
}

/// A second key on the same box (the golden keys the zoom's three controls twice): a clear box
/// over the control that takes no press.
fn also(key: &'static str, inner: El, w: f32, h: f32) -> El {
    el().key(key).size(w, h).child(inner)
}

/// The toolbar's controls: zoom (minus, the figure, plus), Find, Share.
pub fn tools(ui: &Ui, t: &Theme) -> Vec<El> {
    let zoom = ui.media.zoom;
    let step = |key: &'static str, name: &'static str, icon: &'static rune::Icon, by: i32, can: bool| {
        tool_button(
            key,
            name,
            icon,
            13.0,
            if can { ToolState::Idle } else { ToolState::Off },
            t,
        )
        .h(24.0)
        .w(28.0)
        .on_press(with_ui(move |ui| ui.zoom_by(by)))
    };
    let figure = format!("{zoom}%");
    let group = row()
        .key("zoom-group")
        .role("group")
        .label("Zoom")
        .padding(scale::space::S2)
        .gap(scale::space::S1)
        .radius(scale::radius::TILE)
        .fill(t.field)
        .box_shadow(kit::ring_inset(t.separator))
        .child(also(
            "tool-0",
            step("zoom-minus", "Zoom out", &media_icons::MINUS, -1, zoom > ZOOMS[0])
                .shortcut_hint(crate::frames::files::key_label("Minus"))
                .child(
                    kit::glyph("tool-0-icon", &media_icons::MINUS, 13.0, t.text_secondary)
                        .absolute(7.5, 5.5)
                        .opacity(0.0),
                ),
            28.0,
            24.0,
        ))
        .child(also(
            "tool-1",
            kit::label("zoom-pct", figure, ZOOM, t.text_secondary)
                .size(40.0, 24.0)
                .pt(3.5)
                .align(rune::Align::Center),
            40.0,
            24.0,
        ))
        .child(also(
            "tool-2",
            step(
                "zoom-plus",
                "Zoom in",
                &media_icons::PLUS_SMALL,
                1,
                zoom < ZOOMS[ZOOMS.len() - 1],
            )
            .shortcut_hint(crate::frames::files::key_label("Plus"))
            .child(
                kit::glyph("tool-2-icon", &media_icons::PLUS_SMALL, 13.0, t.text_secondary)
                    .absolute(7.5, 5.5)
                    .opacity(0.0),
            ),
            28.0,
            24.0,
        ));
    let finding = ui.media.find.is_some();
    vec![
        group,
        tool_button(
            "tool-3",
            "Find",
            &media_icons::FIND,
            14.0,
            if finding { ToolState::On } else { ToolState::Idle },
            t,
        )
        .shortcut_hint(crate::frames::files::key_label("F"))
        .checked(finding)
        .on_press(with_ui(|ui| {
            if ui.media.find.is_some() {
                ui.close_find();
            } else {
                ui.open_find();
            }
        })),
        tool_button("tool-4", "Share", &media_icons::SHARE, 15.0, ToolState::Idle, t)
            .on_press(with_ui(|ui| ui.intent(Intent::Share))),
    ]
}

/// The edit the find field types into. (With no find bar open nothing reaches this.)
pub fn find_edit(s: &mut State) -> &mut rune::TextEdit {
    match s.viewer.ui.as_mut().and_then(|ui| ui.media.find.as_mut()) {
        Some(find) => &mut find.edit,
        None => &mut s.search,
    }
}

/// The find bar (`.mk-bulk`), under the toolbar.
pub fn find_bar(ui: &Ui, t: &Theme) -> Option<El> {
    let find = ui.media.find.as_ref()?;
    let words = &find.edit.text;
    kit::note_text("find-text", FIND_KEY, words, type_::SEARCH, t.text);
    // The caret stands one point after the words (`.kit-caret`).
    let caret_x = rune::text::advance(words, type_::SEARCH) + 1.0;
    let field = row()
        .key("find-field")
        .role("search")
        .size(260.0, 28.0)
        .pl(9.0)
        .pr(6.0)
        .center_y()
        .radius(scale::radius::FIELD)
        .fill(t.card)
        // The focused field: Amber's ring at 30 %, the deep Amber line inside.
        .box_shadow(kit::ring(3.0, t.accent.alpha(0.3)))
        .box_shadow(rune::Shadow {
            x: 0.0,
            y: 0.0,
            blur: 0.0,
            spread: 1.0,
            color: t.accent_deep,
            inset: true,
        })
        .child(
            el().key("find-field-inner")
                .size(245.0, 17.0)
                .child(
                    text_input(&find.edit, type_::SEARCH)
                        .key(FIND_KEY)
                        .label("Find in this document")
                        .single_line()
                        .color(t.text)
                        .caret(Color::TRANSPARENT, t.selection)
                        .on_edit(find_edit)
                        // Enter in the field: the next match. Shift+Enter is the previous one only while the
                        // keyboard is outside the field (`media::on_key`): a field's submit carries no
                        // modifiers in Rune, and its key hook is not asked for Enter, so in the field
                        // Shift+Enter steps on like Enter. The previous-match chevron is the way back
                        // (named in FRAMES.md and the PR body as a toolkit limit).
                        .on_submit(|s: &mut State, _: &mut rune::Tx| {
                            if let Some(ui) = super::ui(s) {
                                ui.find_step(1);
                            }
                        })
                        .size(245.0, 17.0),
                )
                .child(
                    el().key("find-caret")
                        .absolute(caret_x, 1.5)
                        .size(1.5, 14.0)
                        .radius(1.0)
                        .fill(t.accent_deep),
                ),
        );
    let nav = |key: &'static str, name: &'static str, by: i32, hint: &'static str, turned: bool| {
        let mut icon = kit::glyph(format!("{key}-icon"), &media_icons::CHEV_DOWN, 14.0, t.text_secondary);
        if turned {
            icon = icon.rotate(std::f32::consts::PI);
        }
        row()
            .key(key)
            .role("button")
            .label(name)
            .shortcut_hint(hint)
            .size(28.0, 28.0)
            .center()
            .radius(crate::theme::tokens::radius::CONTROL)
            .hover(t.hover)
            .press(t.press)
            .focusable(true)
            .on_press(with_ui(move |ui| ui.find_step(by)))
            .child(icon)
    };
    let count = ui.find_count();
    Some(
        row()
            .key("find-bar")
            .role("toolbar")
            .label("Find")
            .w_full()
            .h(40.5)
            .px(scale::space::S14)
            .gap(scale::space::S8)
            .center_y()
            .fill(bar_ground(t))
            .border_sides([0.0, 0.0, kit::HAIR, 0.0], t.separator)
            .border_layout()
            .child(kit::glyph("find-bar-icon", &media_icons::FIND, 13.0, t.text_secondary))
            .child(field)
            .child(style::fitted("find-count", &count, style::SUB_MONO, t.text_tertiary))
            .child(nav("find-nav-0", "Next match", 1, "Enter", false))
            .child(nav("find-nav-1", "Previous match", -1, "Shift+Enter", true))
            .child(el().key("find-spacer").grow(1.0))
            .child(
                button(
                    keys("find-done"),
                    "Done",
                    None,
                    Variant::Ghost,
                    Size::Sm,
                    ButtonState::Enabled,
                    t,
                )
                .on_press(with_ui(Ui::close_find)),
            ),
    )
}

/// `.mk-bulk`'s ground.
fn bar_ground(t: &Theme) -> Color {
    rune::color::hex(if t.dark { "#201C17" } else { "#F3F2F1" }).unwrap_or(t.bg)
}

/// A thumbnail's key: page 1 is `thumb-0`.
pub fn thumb_key(page: u32) -> String {
    format!("thumb-{}", page.saturating_sub(1))
}

/// A thumbnail with its number: 64 x 84, the number under it, 12 points to the next.
const THUMB_ROW: f32 = 84.0 + 4.0 + 14.0 + 12.0;

/// The pages' column. It scrolls (the wheel, a touchpad), and only the thumbnails in and near the window are
/// built: a file of 2,000 pages builds a handful per draw, not 6,000 elements.
fn thumbs(doc: &PdfDoc, t: &Theme) -> El {
    let t = *t;
    col()
        .key("thumb-sidebar")
        .role("list")
        .label("Pages")
        .w(120.0)
        .h_full()
        .min_h(0.0)
        .py(scale::space::S16)
        .items_center()
        .fill(t.sidebar_bg)
        .border_sides([0.0, kit::HAIR, 0.0, 0.0], t.separator)
        .border_layout()
        .clip_rounded(0.0)
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .child(
            col()
                .key("thumb-list")
                .items_center()
                .gap(scale::space::S12)
                .growth(rune::GrowthSpec::default())
                .virtual_rows(
                    doc.pages as usize,
                    THUMB_ROW,
                    |_: &State, i| std::borrow::Cow::Owned(format!("thumb-{i}")),
                    move |s: &State, i| thumb(s, i, &t),
                )
                .virtual_rows_version(doc.pages),
        )
}

/// What a page's thumbnail shows (dm-87).
#[derive(Clone)]
pub(crate) enum ThumbFace {
    /// The page's own picture, the one this PC rendered for the page itself (the same confined helper).
    Picture(rune::Pixels),
    /// A plain page: this source renders no pictures at all (the board's fixture), so there is none to wait for.
    Plain,
    /// The page is not rendered yet, or could not be: no page is drawn, only its outline. RC16: every thumbnail was a
    /// blank white page while the page itself rendered.
    NotYet,
}

/// The face of page `n`'s thumbnail. The picture is asked for only once the source holds the page (`Ready`): a
/// thumbnail never sends the renderer a page of its own, which would take the turn of the page being read (the
/// worker serves only the newest page asked).
pub(crate) fn thumb_face(state: super::source::PageState, picture: impl FnOnce() -> Option<rune::Pixels>) -> ThumbFace {
    use super::source::PageState;
    match state {
        PageState::Ready | PageState::LacksText => picture().map_or(ThumbFace::Plain, ThumbFace::Picture),
        PageState::Rendering | PageState::Failed => ThumbFace::NotYet,
    }
}

/// The thumbnail box for a page picture of `(w, h)` pixels: the largest of its ratio inside 64 x 84.
pub(crate) fn thumb_size((w, h): (u32, u32)) -> (f32, f32) {
    let ratio = w.max(1) as f32 / h.max(1) as f32;
    if ratio >= 64.0 / 84.0 {
        (64.0, (64.0 / ratio).round())
    } else {
        ((84.0 * ratio).round(), 84.0)
    }
}

/// One thumbnail of the column: row `i` is page `i + 1`.
fn thumb(s: &State, i: usize, t: &Theme) -> El {
    let n = u32::try_from(i).map_or(u32::MAX, |i| i.saturating_add(1));
    let current = s.viewer.ui.as_ref().is_some_and(|ui| ui.media.page == n);
    let face = s.viewer.ui.as_ref().map_or(ThumbFace::Plain, |ui| {
        thumb_face(ui.page_state(n), || ui.source.picture(&ui.file.id, Picture::Page(n)))
    });
    // The thumbnail keeps its page's shape (a landscape or turned page is not squeezed into the portrait box).
    let (tw, th) = match &face {
        ThumbFace::Picture(pixels) => thumb_size(pixels.size()),
        _ => (64.0, 84.0),
    };
    let page = el().key(format!("thumb-{i}-page")).size(tw, th).radius(2.0);
    let page = match face {
        ThumbFace::Picture(pixels) => page
            .fill(Color::WHITE)
            .clip_rounded(2.0)
            .pixels_fit(&pixels, SurfaceFit::Fill),
        ThumbFace::Plain => page.fill(Color::WHITE),
        ThumbFace::NotYet => page
            .border(kit::HAIR, t.separator)
            .child(el().key(format!("thumb-{i}-not-yet")).size(1.0, 1.0).opacity(0.0)),
    };
    let page = if current {
        page.box_shadow(kit::ring(2.0, t.text))
    } else {
        page.box_shadow(kit::drop(1.0, 4.0, Color::BLACK.alpha(0.14)))
    };
    col()
        .key(format!("thumb-{i}"))
        .role("button")
        .label(format!("Page {n}"))
        .checked(current)
        .items_center()
        .gap(scale::space::S4)
        .focusable(true)
        .cursor(rune::Cursor::Pointer)
        .on_press_tx(move |s: &mut State, tx: &mut rune::Tx| {
            if let Some(ui) = ui(s) {
                ui.go_page(n);
            }
            show_page_from_its_top(tx);
        })
        .child(page)
        .child(style::fitted(
            format!("thumb-{i}-num"),
            &n.to_string(),
            style::CAP_MONO,
            t.text_tertiary,
        ))
}

/// The mark at the page's top-left corner that a turned page is scrolled back to.
const PAGE_TOP: &str = "page-top";

/// After the page changed: the new page is read from its top, wherever the last one was scrolled to.
pub fn show_page_from_its_top(tx: &mut rune::Tx) {
    tx.scroll_into_view(PAGE_TOP);
}

/// Whether the page on screen is fitted to the view. Find's marks are placed in the page's own points at
/// PAGE_W wide, so a page with marks keeps that width.
fn fits(ui: &Ui) -> bool {
    ui.media.zoom == FIT_ZOOM
        && ui
            .media
            .find
            .as_ref()
            .is_none_or(|find| find.matches.iter().all(|m| m.page != ui.media.page))
}

fn page(ui: &Ui) -> El {
    let scale = ui.media.zoom as f32 / 100.0;
    let width = PAGE_W * scale;
    let sheet = el()
        .key("page")
        .role("image")
        .label(format!("Page {}", ui.media.page))
        .radius(2.0)
        .fill(Color::WHITE)
        .box_shadow(kit::drop(4.0, 18.0, Color::BLACK.alpha(0.16)))
        .child(el().key(PAGE_TOP).absolute(0.0, 0.0).size(1.0, 1.0).opacity(0.0));
    // At 100 % the whole page is shown: the largest box at the page's own ratio (as rendered, so a /Rotate or a
    // landscape box is already turned) that the area holds, width and height.
    let sized = |sheet: El, ratio: f32| {
        if fits(ui) { sheet.aspect_fit(ratio) } else { sheet.w(width).h(width / ratio) }
    };
    let picture = ui.source.picture(&ui.file.id, Picture::Page(ui.media.page));
    // Said whether the page is here or on its way: the pages kept are the ones nearest to it.
    ui.source.pages_beside(&ui.file.id, ui.media.page);
    let mut sheet = match picture {
        Some(pixels) => {
            let (w, h) = pixels.size();
            sized(sheet, w.max(1) as f32 / h.max(1) as f32).pixels_fit(&pixels, SurfaceFit::Fill)
        }
        // No picture of this page: a blank page in the box its picture will have, or of the board's shape where the
        // source does not know it. A source that renders pages says what is the matter with this one: on its way, or
        // not renderable.
        None => {
            let sheet = match ui.source.page_shape(&ui.file.id, ui.media.page) {
                Some(ratio) => sized(sheet, ratio),
                None => sheet.w(width).h(560.0 * scale),
            };
            let words = match ui.page_state(ui.media.page) {
                super::source::PageState::Ready | super::source::PageState::LacksText => None,
                super::source::PageState::Rendering => Some(PAGE_RENDERING),
                super::source::PageState::Failed => Some(PAGE_FAILED),
            };
            match words {
                Some(words) => sheet.center().child(
                    kit::label("page-note", words, type_::CAPTION, Color::BLACK.alpha(0.55)).align(rune::Align::Center),
                ),
                None => sheet,
            }
        }
    };
    if let Some(find) = &ui.media.find {
        let ink = |alpha: f32| Color::BLACK.alpha(alpha);
        for (i, m) in find.matches.iter().enumerate() {
            if m.page != ui.media.page {
                continue;
            }
            sheet = sheet.child(
                el().key(format!("mark-{i}"))
                    .absolute(m.x * scale, m.y * scale)
                    .size(m.w * scale, m.h * scale)
                    .radius(2.0)
                    .fill(ink(if i == find.current { 0.32 } else { 0.13 })),
            );
        }
    }
    sheet
}

pub fn body(ui: &Ui, doc: &PdfDoc, t: &Theme) -> El {
    if doc.pages == 0 {
        // No page to draw: said, never a blank page area.
        return super::states::empty_file(&ui.file.name, t);
    }
    row()
        .key("viewer-body")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(thumbs(doc, t))
        .child(
            row()
                .key("page-area")
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .h_full()
                .pt(24.0)
                .pb(24.0)
                .items_start()
                .fill(style::stage(t))
                .clip_rounded(0.0)
                // A page taller or wider than the window (a long page, a zoom above 100 %) is read by
                // scrolling: the wheel or a touchpad, both ways.
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .scroll_xy()
                // A turned page is scrolled back to its top with the area's own 24 points over it.
                .scroll_margin(24.0)
                // The page is centred while it fits. Wider than the area, it starts at the area's left edge,
                // where scrolling reaches all of it (centred there, its left part would lie where no scroll
                // goes): the holder is as wide as the area, or as the page when that is wider.
                .child({
                    let holder = row().key("page-holder").w_full().justify_center();
                    // Fitted, the holder is as tall as the area, so the page's box can use the height too.
                    let holder = if fits(ui) {
                        holder.h_full().items_center()
                    } else {
                        holder
                    };
                    holder.child(page(ui))
                }),
        )
}

#[cfg(test)]
mod thumb_shape_tests {
    use super::thumb_size;

    #[test]
    fn a_landscape_page_gets_a_landscape_thumbnail() {
        let (w, h) = thumb_size((1_782, 1_260));
        assert!(w > h, "{w}x{h}");
        assert_eq!(thumb_size((1_260, 1_782)).1, 84.0);
    }
}
