//! Storage location on the settings kit of variant A (`design/desktop-settings-2026-12/A-location-*`): where new files
//! are stored, inside the EU. One row with a menu of the places (countries only: never a city, never a provider), and
//! once a country is chosen the row "Only store in <country>". A chosen country that cannot take files, a list that is
//! loading and a list that could not load are said, never an empty menu.

use crate::theme::icons_settings as ic;
use crate::theme::tokens::{type_, Theme};
use crate::ui::kit;
use crate::ui::settings_controls as controls;
use crate::ui::settings_grid::{
    group, notice, page, row, skeleton, Back, End, Header, Notice, NoticeTone, Row, SkelGroup,
};
use crate::ui::settings_notice as notices;
use crate::ui::view_state::try_again;
use crate::State;
use rune::{Align, El, Side};

use super::storage::failed_card;
use super::SettingsUi;

/// The key the open menu hangs from: the menu row's own end (`End::Menu`).
const MENU_AT: &str = "row-location-where-menu-at";

pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    let header = Header::new("Storage location")
        .description("Where Beebeeb stores the files you add from now on. Every location is in the EU.")
        .back(Back {
            label: "Storage",
            go: |s| {
                s.settings.pages.storage_location.open = false;
                super::go(s, "DW-0712")
            },
        });
    // No answer, or an answer without a single choice: said, with a way to ask again. Never an empty menu, and never
    // a guess at what the choice was.
    let answer = ui.source.locations();
    if answer.is_none() && (ui.source.locations_loading() || ui.pages.storage_location.loading) {
        let shape = [SkelGroup { title: false, rows: 1 }];
        return (page(header, vec![skeleton(&shape, t)], t), None);
    }
    let chosen = answer.as_ref().and_then(|l| l.chosen().cloned());
    let (Some(l), Some(chosen)) = (answer, chosen) else {
        let card = failed_card(
            "locations-failed",
            "Couldn't load storage locations",
            "Your files stay where they are. New files keep going to the location you chose before.",
            try_again("locations-failed", t).on_press(|s: &mut State| s.settings.source.reload_locations()),
            t,
        );
        return (page(header, vec![card], t), None);
    };

    let mut body = Vec::new();
    if l.unavailable {
        let rest = if l.only_here {
            "Uploads wait until it is."
        } else {
            "New files go wherever Beebeeb places them by default."
        };
        body.push(notice(
            "notice-location",
            Notice {
                tone: NoticeTone::Error,
                text: format!("Your chosen location isn't available right now. {rest}"),
                action: None,
            },
            t,
        ));
    }

    let says = if l.unavailable {
        "Not available right now".to_string()
    } else if chosen.default {
        "Beebeeb places each new file in the EU".to_string()
    } else {
        format!("New files are stored in {}", chosen.name)
    };
    let open = ui.pages.storage_location.open;
    let mut rows = vec![row(
        "row-location-where",
        Row::new(
            &ic::SERVER,
            "Store new files in",
            End::Menu {
                choice: chosen.name.clone(),
                menu_at: MENU_AT.into(),
            },
        )
        .description(says),
        t,
    )
    .on_press(move |s: &mut State| {
        let hot = l_chosen(&s.settings);
        let page = &mut s.settings.pages.storage_location;
        (page.open, page.hot) = (!open, hot);
    })];
    if !chosen.default {
        let on = l.only_here;
        rows.push(
            row(
                "row-location-only",
                Row::new(
                    &ic::PADLOCK,
                    format!("Only store in {}", chosen.name),
                    End::Switch { on, enabled: true },
                )
                .description(format!(
                    "If {} can't take a file, the upload stops and waits",
                    chosen.name
                )),
                t,
            )
            .on_press(move |s: &mut State| s.settings.source.set_only_here(!on)),
        );
    }
    body.push(group(
        "group-location-where",
        None,
        rows,
        Some("Existing files stay where they are. Only new files use the location you choose."),
        t,
    ));

    let overlay = if open {
        let items = l
            .choices
            .iter()
            .enumerate()
            .map(|(i, place)| {
                let hot = i == ui.pages.storage_location.hot;
                let item = controls::menu_item(0, i, &place.name, i == l.chosen, hot, t);
                if place.live {
                    return item.on_press(move |s: &mut State| {
                        s.settings.pages.storage_location.open = false;
                        s.settings.choose_location(i);
                    });
                }
                // Not live: said so, and not a choice.
                item.disabled(true).child(kit::label(
                    format!("menu-0-item-{i}-soon"),
                    "Coming soon",
                    type_::CAPTION,
                    t.text_tertiary,
                ))
            })
            .collect();
        Some(
            controls::menu(0, "Store new files in", 184.0, items, t)
                .focus_group()
                .anchored(MENU_AT, Side::Bottom, Align::End, 4.0)
                .modal(true, |s: &mut State| s.settings.pages.storage_location.open = false),
        )
    } else {
        ui.toast.map(|words| notices::toast(0, words, t))
    };
    (page(header, body, t), overlay)
}

fn l_chosen(ui: &SettingsUi) -> usize {
    ui.source.locations().map_or(0, |l| l.chosen)
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local {
    /// The places menu is open.
    pub open: bool,
    /// The item under the pointer or the keyboard.
    pub hot: usize,
    /// Renders only (A-location-loading): draw the page as if the list was being asked for.
    pub loading: bool,
}
