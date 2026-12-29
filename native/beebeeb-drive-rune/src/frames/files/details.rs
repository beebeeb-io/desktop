//! The details panel of the selected item (`.mk-det`), its facts from `FilesSource::details`.
//! Its three controls act on the selection: the Available offline switch, Share… (DW-0407) and
//! Version history (DW-0413).

use super::source::Details;
use super::Intent;
use crate::frames::shared::dialogs::only_yours_flow::Note;
use crate::source::DriveItem;
use crate::theme::file_icons::icon_for_item;
use crate::theme::{icons, icons_files};
use crate::theme::scale;
use crate::theme::tokens::{radius, type_, Theme};
use crate::ui::button::{self, ButtonKeys, ButtonState, Size, Variant};
use crate::ui::detail_pane::{action_button, encrypted_badge, encrypted_words, meta_row, page_preview, pane, preview};
use crate::ui::{banner, file_list, kit};
use crate::State;
use rune::{col, el, row, El, Span, Tx};

/// `ui::detail_pane::switch_card`, with a switch that switches: a card with a title, a second line
/// and the switch. Keys: `<key>-card`, `<key>-label`, `<key>-detail`, `<key>-switch`, `<key>-knob`.
fn offline_card(key: &str, title: &str, sub: &str, on: bool, t: &Theme) -> El {
    row()
        .key(format!("{key}-card"))
        .w_full()
        .min_h(40.0)
        .px(scale::space::S10)
        .gap(scale::space::S8)
        .center_y()
        .radius(radius::LG)
        .fill(t.card)
        .box_shadow(kit::ring(kit::HAIR, t.separator))
        .child(
            col()
                .key(format!("{key}-text"))
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(kit::label(format!("{key}-label"), title, type_::ITEM_TITLE, t.text).truncate())
                .child(kit::label(format!("{key}-detail"), sub, type_::BODY.lh(15.0), t.text_tertiary).truncate()),
        )
        .child(
            crate::ui::switch::switch_sized(&format!("{key}-switch"), "", on, true, crate::ui::button::Size::Md, t)
                .label(title)
                .description(sub)
                .on_press_tx(|s: &mut State, tx: &mut Tx| {
                    s.toggle_keep_offline(tx);
                }),
        )
}

/// Who can open this item of a shared folder, and the button that opens its folder's question (DW-0524, DW-0535b).
/// Keys: `only-note`, `only-note-icon`, `only-note-line`, `only-share-box`, `only-share-btn`.
fn only_yours_note(note: Note, t: &Theme) -> El {
    let mut words = note_words("only-note", note.line, t);
    if let Some((label, root)) = note.share {
        let keys = ButtonKeys {
            root: "only-share-box".into(),
            icon: "only-share-icon".into(),
            label: "only-share-btn".into(),
        };
        words = words.child(banner::pressable(
            button::button(keys, &label, None, Variant::Secondary, Size::Sm, ButtonState::Enabled, t),
            move |s: &mut State, _: &mut Tx| {
                s.frames.shared.open_only_yours_of(&root);
            },
        ));
    }
    note_box("only-note", words, t)
}

/// What the details say of an item that is somebody else's and not shared with this account yet (DW-0524c).
pub(super) fn closed_words(is_folder: bool) -> &'static str {
    if is_folder {
        "This folder isn't shared with you yet. Ask its owner to open Beebeeb and share it."
    } else {
        "This file isn't shared with you yet. Ask its owner to open Beebeeb and share it."
    }
}

/// A note's words: its line, and room for a button under it. Keys: `<key>-text`, `<key>-line`.
fn note_words(key: &str, line: impl Into<String>, t: &Theme) -> El {
    col()
        .key(format!("{key}-text"))
        .grow(1.0)
        .min_w(0.0)
        .gap(scale::space::S8)
        .items_start()
        .child(kit::label(format!("{key}-line"), line.into(), banner::TEXT, t.text_secondary).wrap())
}

/// The calm box of a note, with one person before its words. Keys: `<key>`, `<key>-icon`.
fn note_box(key: &str, words: El, t: &Theme) -> El {
    let (wash, ink) = banner::tone(banner::Tone::Neutral, t);
    row()
        .key(key.to_string())
        .w_full()
        .px(scale::space::S12)
        .py(scale::space::S9)
        .gap(scale::space::S10)
        .items_start()
        .radius(radius::LG)
        .fill(wash)
        .child(kit::glyph(format!("{key}-icon"), &icons_files::ONE_PERSON, 16.0, ink))
        .child(words)
}

/// The width of `ui::detail_pane`'s pane, kept free while nothing is selected.
const PANE_W_EMPTY: f32 = 284.0;

/// What the panel's picture well holds.
pub enum Well {
    /// The board's sample (a fixture).
    StandIn,
    /// The file's own picture.
    Picture(rune::Pixels),
    /// A photo or a video whose picture is not here (yet): its kind's icon.
    Kind,
    /// Anything else: a drawn page.
    Page,
}

/// `picture`: what the item's facts say ([`Details::picture`]).
pub fn well_of(s: &State, item: &DriveItem, picture: bool) -> Well {
    let thumbs = s.global.grid.thumbs.as_ref();
    if !thumbs.real() {
        return if picture { Well::StandIn } else { Well::Page };
    }
    if !crate::frames::global::grid::pictured(item) {
        return Well::Page;
    }
    thumbs.whole(&item.id).map_or(Well::Kind, Well::Picture)
}

/// `well`: what stands in the picture well ([`well_of`]). `pin`: `Some(pinned)` when the item is a folder that can be pinned to the sidebar. `not_shared_yet`: the item is
/// somebody else's and has no name or content here, so the pane says who can share it and offers nothing that needs
/// them.
pub fn details_pane(
    item: Option<(&DriveItem, Details, Option<Note>)>,
    well: Well,
    pin: Option<bool>,
    not_shared_yet: bool,
    t: &Theme,
) -> El {
    let Some((item, d, note)) = item else {
        // Its place stays, bare: the list must not shrink under the pointer when a click selects a row, or
        // the second click of a double-click lands on the pane that just opened and the row never opens.
        return el().key("detail-pane-empty").w(PANE_W_EMPTY).h_full();
    };
    // Free up space, under the Available offline card: where the item has a copy on this PC and the engine can free it.
    let on_this_pc = (cfg!(test) || beebeeb_engine::free_up_space::SELECTION_RECLAIM)
        && matches!(item.place(), Some("on_this_pc" | "available_offline"));
    let kind_line = if d.size.is_empty() {
        d.kind.clone()
    } else {
        format!("{} \u{00B7} {}", d.kind, d.size)
    };
    // The size is a figure: JetBrains Mono inside the Inter line.
    let figure = Span {
        start: (kind_line.len() - d.size.len()) as u32,
        end: kind_line.len() as u32,
        mono: true,
        ..Span::default()
    };
    let picture = match well {
        // A picture fills the well (`.mk-prev.mk-ph`).
        Well::StandIn => file_list::thumbnail(preview(el().key("preview-picture"), t)),
        Well::Picture(p) => preview(el().key("preview-picture"), t).pixels_fit(&p, rune::SurfaceFit::Fill),
        Well::Kind => preview(
            crate::ui::file_icon::file_icon("preview-picture", icon_for_item(item), 44.0, t),
            t,
        ),
        Well::Page => preview(page_preview(t), t),
    };

    let mut facts = col()
        .key("detail-meta")
        .role("list")
        .gap(scale::space::S6)
        .child(meta_row("detail-changed", "Changed", &d.changed, true, t));
    if let Some(v) = &d.changed_on {
        facts = facts.child(meta_row("detail-changed-on", "Changed on", v, false, t));
    }
    if let Some(v) = &d.added {
        facts = facts.child(meta_row("detail-added", "Added", v, true, t));
    }
    facts = facts.child(meta_row("detail-where", "Where", &d.where_, false, t));
    if let Some(v) = &d.versions {
        facts = facts.child(meta_row("detail-version-history", "Version history", v, true, t));
    }
    if !d.shared.is_empty() {
        facts = facts.child(meta_row("detail-shared", "Shared", &d.shared, false, t));
    }

    let offline = (!not_shared_yet)
        .then(|| offline_card("offline", "Available offline", &d.offline_note, d.kept_offline, t));
    // `.mk-det > button.kit-btn-ghost`: as wide as the panel, words and mark in its middle, no
    // box. It is a child of the panel like the card above it and the two buttons below it.
    let free_up = on_this_pc.then(|| {
        row()
            .key("free-up-box")
            .role("button")
            .label("Free up space")
            .description(concat!(
                "Removes the copy on ",
                beebeeb_engine::device_word!(),
                ". It stays in Beebeeb and downloads again when you open it."
            ))
            .w_full()
            .h(22.0)
            .gap(scale::space::S7)
            .center()
            .radius(radius::MD)
            .hover(t.hover)
            .press(t.press)
            .focusable(true)
            .child(kit::glyph("free-up-icon", &icons::CLOUD, 14.0, t.text_secondary))
            .child(kit::label(
                "free-up-btn",
                "Free up space",
                type_::BUTTON_SM,
                t.text_secondary,
            ))
            .on_press_tx(|s: &mut State, tx: &mut Tx| {
                s.free_up_space(tx);
            })
    });

    let newer = super::list::newer_not_opened(item.pc_status.as_deref())
        .map(|words| kit::label("detail-newer", words, type_::CAPTION, t.text_secondary).wrap().w_full());

    let pin_row = pin.map(|pinned| {
        let words = if pinned { "Unpin from sidebar" } else { "Pin to sidebar" };
        action_button("pin", words, &icons::PIN, t).on_press_tx(|s: &mut State, tx: &mut Tx| s.toggle_pin(tx))
    });

    pane(t)
        .child(picture)
        .child(
            col()
                .key("detail-name-group")
                .child(kit::label("detail-name", item.name.clone(), type_::HEAD, t.text).truncate())
                .child(
                    kit::label("detail-kind", kind_line, type_::CAPTION, t.text_tertiary)
                        .spans(vec![figure])
                        .mt(2.0),
                ),
        )
        .child(encrypted_badge(encrypted_words(&item.name, item.is_folder), t))
        .children(newer)
        .children(note.map(|note| only_yours_note(note, t)))
        .children(not_shared_yet.then(|| {
            let words = note_words("closed-note", closed_words(item.is_folder), t);
            note_box("closed-note", words, t)
        }))
        .child(facts)
        .children(offline)
        .children(free_up)
        .children(pin_row)
        // Neither can be done with an item that has no name and no content here.
        .children((!not_shared_yet).then(|| {
            row()
                .key("detail-actions")
                .gap(scale::space::S8)
                .child(
                    action_button("share", "Share\u{2026}", &icons::SHARE, t)
                        .on_press_tx(|s: &mut State, tx: &mut rune::Tx| s.ask_share(tx)),
                )
                // A folder has no versions.
                .children((!item.is_folder).then(|| {
                    action_button("versions", "Version history", &icons::VERSION_HISTORY, t)
                        .on_press(|s: &mut State| s.intent(Intent::Frame("DW-0413")))
                }))
        }))
}
