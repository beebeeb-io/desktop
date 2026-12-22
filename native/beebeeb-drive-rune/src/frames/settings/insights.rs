//! Storage insights on the settings kit of variant A (`design/desktop-settings-2026-12/A-insights-*`): where the storage
//! goes, by type and by the largest files (a file opens its folder in Files). Loading is the page's own shape, could not
//! load is a card with its retry, nothing stored yet is an empty card.

use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::kit;
use crate::ui::settings_grid::{empty_card, grid, group, page, row, skeleton, Back, End, Header, Row, SkelGroup};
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
fn kind_row(i: usize, kind: &KindShare, share: f32, t: &Theme) -> El {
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
                .child(type_bar(i, share, t)),
        )
        .child(
            hrow()
                .key(format!("{key}-value-box"))
                .min_w(VALUE_MIN_W)
                .justify_end()
                .child(kit::label(format!("{key}-value"), size, grid::VALUE, t.text_tertiary)),
        )
}

/// The value column is at least this wide, so every bar above it is the same length.
const VALUE_MIN_W: f32 = 64.0;

/// A bar's track is 4 pt thick (the grid's), the same length in every row.
fn type_bar(i: usize, share: f32, t: &Theme) -> El {
    let key = format!("insbar-{i}");
    el().key(key.clone())
        .w_full()
        .h(4.0)
        .fill(t.text.alpha(0.08))
        .clip_rounded(2.0)
        .child(
            el().key(format!("{key}-fill"))
                .w_frac(share.clamp(0.0, 1.0))
                .h(4.0)
                .radius(crate::theme::scale::radius::PILL)
                .fill(t.text_secondary),
        )
}

/// "221.6 GB · 3,140 files" -> (bytes, files); decimal units, as the board shows storage.
fn parse_says(says: &str) -> Option<(f64, u64)> {
    let mut parts = says.split(" \u{b7} ");
    let mut size = parts.next()?.split_whitespace();
    let n: f64 = size.next()?.replace(',', "").parse().ok()?;
    let unit = match size.next()? {
        "B" => 1.0,
        "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    let files = parts
        .next()
        .and_then(|f| f.split_whitespace().next())
        .and_then(|n| n.replace(',', "").parse().ok())
        .unwrap_or(0);
    Some((n * unit, files))
}

/// Each kind's bar against all the kinds together (the largest never fills its bar), by size.
/// Falls back to the data's own share when a size does not read.
fn shares(kinds: &[KindShare]) -> Vec<f32> {
    let sizes: Vec<Option<f64>> = kinds.iter().map(|k| parse_says(&k.says).map(|s| s.0)).collect();
    let total: f64 = sizes.iter().flatten().sum();
    kinds
        .iter()
        .zip(&sizes)
        .map(|(k, s)| match s {
            Some(b) if total > 0.0 && sizes.iter().all(Option::is_some) => (b / total) as f32,
            _ => k.share,
        })
        .collect()
}

/// "4,424 files: 3,140 media, 1,032 documents and 252 other."
fn types_note(d: &InsightsData) -> String {
    let files = d.totals.split(" \u{b7} ").next().unwrap_or(&d.totals);
    let counts: Vec<String> = d
        .kinds
        .iter()
        .filter_map(|k| parse_says(&k.says).map(|s| format!("{} {}", fmt_count(s.1), k.name.to_lowercase())))
        .collect();
    if counts.len() != d.kinds.len() || counts.is_empty() {
        return files.to_string();
    }
    let (last, head) = counts.split_last().unwrap();
    if head.is_empty() {
        format!("{files}: {last}.")
    } else {
        format!("{files}: {} and {last}.", head.join(", "))
    }
}

fn fmt_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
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
    // A plan named by its size ("1 TB plan") reads "Beebeeb plan".
    let plan = if plan.starts_with(|c: char| c.is_ascii_digit()) {
        "Beebeeb plan"
    } else {
        plan
    };
    let usage = use_card(
        "summary-insights",
        &d.used,
        &d.total,
        format!("{} \u{b7} {plan}", d.free_says),
        d.share,
        t,
    );
    let bars = shares(&d.kinds);
    let kinds = d
        .kinds
        .iter()
        .enumerate()
        .map(|(i, k)| kind_row(i, k, bars[i], t))
        .collect();
    let by_type = group("group-insights-type", Some("By type"), kinds, Some(&types_note(d)), t);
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
