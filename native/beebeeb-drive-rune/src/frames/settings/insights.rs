//! Storage insights on the settings kit of variant A (`design/desktop-settings-2026-12/A-insights-*`): where the storage
//! goes, by type and by the largest files (a file opens its folder in Files). Loading is the page's own shape, could not
//! load is a card with its retry, nothing stored yet is an empty card.

use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::kit;
use crate::ui::settings_grid::{empty_card, grid, group, page, row, skeleton, Back, End, Header, Row, SkelGroup};
use crate::ui::settings_meter as meters;
use crate::ui::view_state::try_again;
use crate::State;
use rune::{col, el, row as hrow, El};

use super::drive::{Insights, InsightsData, KindShare};
use super::storage::{failed_card, use_card};
use super::{Intent, SettingsUi};

fn kind_icon(kind: &str) -> &'static rune::Icon {
    match kind {
        "Media" => &ic::IMAGE,
        "Documents" => &ic::DOCUMENT,
        _ => &ic::BOX,
    }
}

/// A kind of file: its name over a bar against the largest kind's, its size at the end (no arrow: it opens nothing).
fn kind_row(i: usize, kind: &KindShare, t: &Theme) -> El {
    let key = format!("row-insights-type-{i}");
    let size = kind.says.split(" \u{b7} ").next().unwrap_or(&kind.says).to_string();
    hrow()
        .key(key.clone())
        .role("listitem")
        .label(format!("{}: {}", kind.name, kind.says))
        .w_full()
        .h(grid::ROW_H)
        .px(grid::ROW_PAD)
        .gap(grid::ROW_GAP)
        .center_y()
        .child(
            el().key(format!("{key}-icon-box"))
                .w(grid::ICON)
                .h(grid::ICON)
                .center()
                .child(kit::glyph(
                    format!("{key}-icon"),
                    kind_icon(&kind.name),
                    grid::ICON,
                    t.text_secondary,
                )),
        )
        .child(
            col()
                .key(format!("{key}-text"))
                .grow(1.0)
                .min_w(0.0)
                .gap(6.0)
                .child(kit::label(
                    format!("{key}-title"),
                    kind.name.clone(),
                    grid::ROW_TITLE,
                    t.text,
                ))
                .child(meters::bar(i, kind.share, t.text_secondary, t)),
        )
        .child(kit::label(format!("{key}-value"), size, grid::VALUE, t.text_tertiary))
}

/// "The 50 largest are listed, down to 48 MB. A file opens in its folder in Files."
fn largest_note(d: &InsightsData) -> String {
    const TAIL: &str = "A file opens in its folder in Files.";
    let Some((words, size)) = &d.more else {
        return TAIL.into();
    };
    let more: usize = words
        .split_whitespace()
        .nth(1)
        .and_then(|n| n.replace(',', "").parse().ok())
        .unwrap_or(0);
    format!(
        "The {} largest are listed, down to {size}. {TAIL}",
        d.largest.len() + more
    )
}

fn ready(d: &InsightsData, t: &Theme) -> Vec<El> {
    let plan = d.plan.split(" \u{b7} ").next().unwrap_or(&d.plan);
    let usage = use_card(
        "summary-insights",
        &d.used,
        &d.total,
        format!("{} \u{b7} {plan}", d.free_says),
        d.share,
        t,
    );
    let kinds = d.kinds.iter().enumerate().map(|(i, k)| kind_row(i, k, t)).collect();
    let by_type = group("group-insights-type", Some("By type"), kinds, Some(&d.totals), t);
    // A file shows its name, its folders after it, and its size before the arrow; it opens in Files.
    let files = d
        .largest
        .iter()
        .enumerate()
        .map(|(i, file)| {
            let id = file.id.clone();
            let mut parts: Vec<&str> = file.path.split('/').collect();
            let name = parts.pop().unwrap_or(&file.path).to_string();
            let mut r = Row::new(kind_icon(&file.kind), name, End::Arrow(Some(file.size.clone())));
            if !parts.is_empty() {
                r = r.description(parts.join(" \u{203a} "));
            }
            row(&format!("row-insights-file-{i}"), r, t).on_press(move |s: &mut State| {
                s.settings.ask(Intent::ShowInFiles(id.clone()));
                super::go(s, "DW-0401");
            })
        })
        .collect();
    let largest = group(
        "group-insights-largest",
        Some("Largest files"),
        files,
        Some(&largest_note(d)),
        t,
    );
    vec![usage, by_type, largest]
}

pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    let header = Header::new("Storage insights")
        .description(concat!(
            "Where your storage goes, by type and by your largest files.\nWorked out on ",
            beebeeb_engine::device_word!(),
            ", from files that are already encrypted."
        ))
        .back(Back {
            label: "Storage",
            go: |s| super::go(s, "DW-0712"),
        });
    let body = match ui.drive.insights() {
        Insights::Loading => vec![skeleton(
            &[
                SkelGroup { title: false, rows: 1 },
                SkelGroup { title: false, rows: 3 },
                SkelGroup { title: false, rows: 7 },
            ],
            t,
        )],
        Insights::Failed(why) => vec![failed_card(
            "insights-failed",
            "Couldn't load your insights",
            why,
            try_again("insights-failed", t).on_press(|s: &mut State| s.settings.drive.reload_insights()),
            t,
        )],
        Insights::Empty => vec![empty_card(
            "insights-empty",
            &ic::DATABASE,
            "Nothing is stored yet",
            "Once you add files, you'll see where your storage goes, by type and by your largest files.",
            t,
        )],
        Insights::Ready(data) => ready(data, t),
    };
    (page(header, body, t), None)
}

#[cfg(test)]
#[path = "tests_insights_reveal.rs"]
mod reveal_tests;

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;
