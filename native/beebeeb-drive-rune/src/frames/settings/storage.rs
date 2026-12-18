//! Storage on the settings kit of variant A (`design/desktop-settings-2026-12/A-storage-*`): the use card, what uses
//! your space (the kinds, Thumbnails and previews, Older versions when the engine can say, Trash), and the way to Storage insights and Storage location. Also the
//! two limit dialogs (DW-0713, DW-0714) and the question before downloaded copies are removed (DW-0780), which the Sync
//! page opens.
//!
//! **Honest states.** The card is drawn only when the use is known (both figures). Until then: the page's own shape in
//! grey while it is read, or a card that says it could not be read, with a retry that really asks again. Never a blank
//! " used of ".

use crate::theme::icons_settings as ic;
use crate::theme::scale::space as sp;
use crate::theme::tokens::{red_text, type_, Theme};
use crate::ui::kit;
use crate::ui::settings_dialog::{self as dialogs, Weight};
use crate::ui::settings_grid::{group, page, row, skeleton, summary_with_symbol, End, Header, Row, SkelGroup, Summary};
use crate::ui::settings_meter as meters;
use crate::ui::settings_notice::{self as notices, Tone};
use crate::ui::settings_shell::{PANE_TITLE, SUB};
use crate::ui::view_state::try_again;
use crate::State;
use rune::tok::Family;
use rune::{col, el, row as hrow, El};

use super::drive::{Insights, Kept, UseKind};
use super::{Dialog, SettingsUi};

fn icon_of(kind: UseKind) -> &'static rune::Icon {
    match kind {
        UseKind::Photos => &ic::IMAGE,
        UseKind::Files => &ic::FOLDER,
        UseKind::Previews => &ic::GRID,
    }
}

/// The title each kind has on the frame (A-storage): the source may word a kind its own way ("Photos and media",
/// "Documents", "Other files", "Backups"), the page says the frame's words.
fn title_of(kind: UseKind) -> &'static str {
    match kind {
        UseKind::Photos => "Photos and videos",
        UseKind::Files => "Files",
        UseKind::Previews => "Thumbnails and previews",
    }
}

/// The rows of "What uses your space": one per kind, in the source's order, with the frame's words. "Thumbnails and
/// previews" is always there (it opens its sub-page), after Files when the source did not list it; its size is the
/// kind's own, else what previews report, else none.
fn use_rows(st: &super::drive::Storage) -> Vec<(UseKind, &'static str, Option<String>)> {
    let mut rows: Vec<(UseKind, &'static str, Option<String>)> = Vec::new();
    for (kind, _, size) in &st.kinds {
        if !rows.iter().any(|r| r.0 == *kind) {
            rows.push((*kind, title_of(*kind), Some(size.clone())));
        }
    }
    match rows.iter_mut().find(|r| r.0 == UseKind::Previews) {
        Some(r) => {
            if r.2.as_deref().is_some_and(str::is_empty) {
                r.2 = None;
            }
        }
        None => {
            let at = rows
                .iter()
                .position(|r| r.0 == UseKind::Files)
                .map_or(rows.len(), |i| i + 1);
            let size = Some(st.previews.used.clone()).filter(|s| !s.is_empty());
            rows.insert(at, (UseKind::Previews, title_of(UseKind::Previews), size));
        }
    }
    // The frame's order whatever the source's: Photos and videos, Files, Thumbnails and previews.
    rows.sort_by_key(|r| match r.0 {
        UseKind::Photos => 0,
        UseKind::Files => 1,
        UseKind::Previews => 2,
    });
    rows
}

/// Whether the card has its two figures. Once it has, the pane draws.
fn use_known(st: &super::drive::Storage) -> bool {
    !st.used.is_empty() && !st.total.is_empty()
}

/// A 40 tile with a mark in it: grey for a card that says something, red for one that says it failed.
fn tile(key: &str, icon: &'static rune::Icon, failed: bool, t: &Theme) -> El {
    let (fill, ink) = if failed {
        (t.red.alpha(0.08), red_text(t.dark))
    } else {
        (t.paper3, t.text)
    };
    let mut e = el()
        .key(format!("{key}-symbol"))
        .a11y_hidden()
        .size(40.0, 40.0)
        .center()
        .radius(10.0)
        .fill(fill)
        .child(kit::glyph(format!("{key}-mark"), icon, 20.0, ink));
    if failed {
        e = e.box_shadow(kit::ring(kit::HAIR, t.red.alpha(0.30)));
    }
    e
}

/// The use card: a tile, "240 GB of 1 TB used", a line under it, and the bar across the card (`share`, 0 to 1).
pub(super) fn use_card(key: &str, used: &str, total: &str, line: String, share: f32, t: &Theme) -> El {
    let bar = el()
        .key(format!("{key}-bar"))
        .role("meter")
        .label(format!("{used} used of {total}"))
        .w_full()
        .h(8.0)
        .mt(12.0)
        .radius(4.0)
        .fill(t.separator)
        .clip_rounded(4.0)
        .child(
            el().key(format!("{key}-bar-fill"))
                .w_frac(share.clamp(0.0, 1.0))
                .h(8.0)
                .radius(4.0)
                .fill(t.text),
        );
    summary_with_symbol(
        key,
        Summary {
            symbol: &ic::DATABASE,
            title: format!("{used} of {total} used"),
            line,
            button: None,
        },
        tile(key, &ic::DATABASE, false, t),
        t,
    )
    .role("status")
    .child(bar)
}

/// A card that says what could not be read, with the retry in it.
pub(super) fn failed_card(key: &str, title: &str, why: &str, retry: El, t: &Theme) -> El {
    summary_with_symbol(
        key,
        Summary {
            symbol: &ic::WARN_CIRCLE,
            title: title.into(),
            line: why.into(),
            button: Some(retry),
        },
        tile(key, &ic::WARN_CIRCLE, true, t),
        t,
    )
    .role("alert")
}

/// The free space and the plan, as the card's second line: only what insights read.
fn card_line(ui: &SettingsUi) -> String {
    match ui.drive.insights() {
        Insights::Ready(d) => format!(
            "{} \u{b7} {}",
            d.free_says,
            plan_word(d.plan.split(" \u{b7} ").next().unwrap_or(&d.plan))
        ),
        _ => "Your Beebeeb storage".into(),
    }
}

/// The frame says "Drive plan"; a plan named by its size ("1 TB plan") repeats the figure the card already has.
fn plan_word(plan: &str) -> &str {
    if plan.starts_with(|c: char| c.is_ascii_digit()) {
        "Drive plan"
    } else {
        plan
    }
}

fn links(ui: &SettingsUi, t: &Theme) -> El {
    let place = ui.source.general().storage_location.clone();
    group(
        "group-storage-links",
        Some("Insights and location"),
        vec![
            row(
                "row-storage-insights",
                Row::new(&ic::ACTIVITY, "Storage insights", End::Arrow(None))
                    .description("By type, and your largest files"),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0783")),
            row(
                "row-storage-location",
                Row::new(&ic::SERVER, "Storage location", End::Arrow(Some(place)))
                    .description("Where new files are stored, always in the EU"),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0788")),
        ],
        None,
        t,
    )
}

pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    let st = ui.drive.storage();
    let header = Header::new("Storage").description("What uses your space, and where new files are stored.");
    let blank = ui.pages.storage.blank;
    let body = if blank || !use_known(&st) {
        match ui.drive.insights() {
            Insights::Loading => vec![skeleton(
                &[
                    SkelGroup { title: false, rows: 1 },
                    SkelGroup { title: false, rows: 5 },
                    SkelGroup { title: false, rows: 2 },
                ],
                t,
            )],
            other => {
                let why = match other {
                    Insights::Failed(why) => why.as_str(),
                    _ => "Beebeeb could not read how much space you use.",
                };
                vec![
                    failed_card(
                        "storage-failed",
                        "Couldn't load your storage",
                        why,
                        try_again("storage-failed", t).on_press(|s: &mut State| s.settings.drive.reload_insights()),
                        t,
                    ),
                    links(ui, t),
                ]
            }
        }
    } else {
        let mut rows = Vec::new();
        for (i, (kind, title, size)) in use_rows(&st).into_iter().enumerate() {
            let key = format!("row-storage-use-{i}");
            if kind == UseKind::Previews {
                rows.push(
                    row(
                        &key,
                        Row::new(icon_of(kind), title, End::Arrow(size)).description(concat!(
                            "Size, format and the copies on ",
                            beebeeb_engine::device_word!()
                        )),
                        t,
                    )
                    .on_press(|s: &mut State| super::go(s, "DW-0744")),
                );
                continue;
            }
            rows.push(row(
                &key,
                Row::new(icon_of(kind), title, End::Value(size.unwrap_or_default())),
                t,
            ));
        }
        if !st.older_versions.is_empty() {
            rows.push(row(
                "row-storage-older-versions",
                Row::new(&ic::CLOCK, "Older versions", End::Value(st.older_versions.clone())),
                t,
            ));
        }
        rows.push(
            row(
                "row-storage-trash",
                Row::new(&ic::TRASH, "Trash", End::Arrow(Some(st.trash.clone()))),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-0747")),
        );
        vec![
            use_card(
                "summary-storage",
                &st.used,
                &st.total,
                card_line(ui),
                st.shares[0] + st.shares[1],
                t,
            ),
            group(
                "group-storage-uses",
                Some("What uses your space"),
                rows,
                Some("Need more space? Plans are on beebeeb.io."),
                t,
            ),
            links(ui, t),
        ]
    };
    let overlay = match ui.dialog {
        Some(Dialog::Limit(which)) => Some(limit(ui, which, 4, t)),
        Some(Dialog::FreeUp) => Some(free_up(ui, 4, t)),
        _ => ui.toast.map(|words| notices::toast(0, words, t)),
    };
    (page(header, body, t), overlay)
}

/// The limit dialog (DW-0713, DW-0714): the figure, a slider over the range this PC allows,
/// and what the limit means. `first` is the index of its first button in the frame.
pub fn limit(ui: &SettingsUi, which: Kept, first: usize, t: &Theme) -> El {
    const W: f32 = 392.0;
    let st = ui.drive.storage();
    let l = match which {
        Kept::Downloaded => st.downloaded.limit,
        Kept::Previews => st.previews.limit,
    };
    let gb = ui.draft_gb.clamp(l.min_gb, l.max_gb);
    let (lo, hi) = (l.min_gb, l.max_gb);
    let range = l.clone();
    let slider = meters::slider(which.title(), W, l.at_for(gb), t)
        .range_value(f64::from(gb), f64::from(lo), f64::from(hi))
        .range_step(1.0)
        .on_step(move |s: &mut State, d: i32, _| {
            let now = i64::from(s.settings.draft_gb) + i64::from(d);
            s.settings.draft_gb = now.clamp(i64::from(lo), i64::from(hi)) as u32;
        })
        .on_step_limit(move |s: &mut State, max: bool, _| s.settings.draft_gb = if max { hi } else { lo })
        .on_drag(move |s: &mut State, drag: &mut rune::Drag, _| {
            if drag.w > 0.0 {
                s.settings.draft_gb = range.gb_at(drag.x / drag.w);
            }
        });
    let mono_cap = |key: &str, gb: u32| kit::label(key, format!("{gb} GB"), type_::KBD, t.text_tertiary);
    let body = vec![
        kit::label(
            "dlg-figure",
            format!("{gb} GB"),
            PANE_TITLE.family(Family::Mono),
            t.text,
        ),
        col().key("slider-box").w_full().gap(sp::S4).child(slider).child(
            hrow()
                .key("slider-ends")
                .w_full()
                .child(mono_cap("slider-min", lo))
                .child(el().key("slider-ends-gap").grow(1.0))
                .child(mono_cap("slider-max", hi)),
        ),
        kit::label("dlg-text-0", l.says.clone(), SUB, t.text_tertiary).wrap(),
    ];
    let foot = vec![
        dialogs::button(first, "Save", Weight::Primary, t)
            .default_button()
            .on_press(move |s: &mut State| {
                let gb = s.settings.draft_gb;
                s.settings.drive.set_limit(which, gb);
                s.settings.dialog = None;
            }),
        dialogs::button(first + 1, "Cancel", Weight::Quiet, t).on_press(|s: &mut State| s.settings.dialog = None),
    ];
    dialogs::dialog(which.title(), 440.0, which.title(), None, body, foot, t)
        .modal(false, |s: &mut State| s.settings.dialog = None)
}

/// Free up space (DW-0780): asked before the downloaded copies leave this PC.
pub fn free_up(ui: &SettingsUi, first: usize, t: &Theme) -> El {
    let used = ui.drive.storage().downloaded.used;
    let foot = vec![
        dialogs::button(first, "Free up space", Weight::Primary, t)
            .default_button()
            .on_press(|s: &mut State| {
                s.settings.drive.clear(Kept::Downloaded);
                s.settings.dialog = None;
                s.settings.toast = Some(concat!(
                    "Downloaded copies removed from ",
                    beebeeb_engine::device_word!()
                ));
            }),
        dialogs::button(first + 1, "Cancel", Weight::Quiet, t).on_press(|s: &mut State| s.settings.dialog = None),
    ];
    dialogs::alert(
        "Free up space",
        380.0,
        notices::tile(0, Tone::Neutral, &ic::DOWNLOAD_TRAY, t),
        &format!("Free up {used}?"),
        concat!(
            "Downloaded copies are removed from ",
            beebeeb_engine::device_word!(),
            ". Your files stay in Beebeeb and download again when you open them. Available offline files stay."
        ),
        foot,
        t,
    )
    .modal(false, |s: &mut State| s.settings.dialog = None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::settings::drive::{BoardDrive, DriveSettings};

    #[test]
    fn previews_row_is_always_there_with_the_frames_words() {
        let mut st = BoardDrive::new().storage();
        st.kinds = vec![
            (UseKind::Photos, "Photos and media", "216 GB".into()),
            (UseKind::Files, "Documents", "19 GB".into()),
            (UseKind::Files, "Other files", "1 GB".into()),
        ];
        st.previews.used = String::new();
        let rows = use_rows(&st);
        let titles: Vec<&str> = rows.iter().map(|r| r.1).collect();
        assert_eq!(
            titles,
            [
                "Photos and videos",
                "Files",
                "Thumbnails and previews"
            ]
        );
        assert_eq!(rows[2].2, None);
        assert_eq!(plan_word("1 TB plan"), "Drive plan");
    }

    fn keys_of(ui: impl FnOnce(&mut crate::State)) -> Vec<String> {
        let mut state = crate::init();
        ui(&mut state);
        let env = rune::Env {
            system_dark: false,
            scale: 2.0,
        };
        let mut rt = rune::Runtime::new(state, crate::view, (958.0, 718.0), env);
        rt.frame(0.0);
        rt.frame(0.016);
        rt.elements().into_iter().filter_map(|e| e.key).collect()
    }

    fn keys_with(insights: Insights) -> Vec<String> {
        keys_of(|s| {
            assert!(crate::frames::settings::scene("DW-0712", s));
            s.settings.drive = Box::new(BoardDrive::new().with_insights(insights));
        })
    }

    /// The use is known and the insights are still out (or did not come): the card and the groups draw at once, with
    /// no loading shape and no failed card.
    #[test]
    fn storage_draws_the_card_before_the_insights_arrive() {
        for insights in [Insights::Loading, Insights::Failed("offline".into()), Insights::Empty] {
            let keys = keys_with(insights.clone());
            assert!(keys.iter().any(|k| k == "summary-storage"), "{insights:?}: the card");
            assert!(
                keys.iter().any(|k| k == "group-storage-uses"),
                "{insights:?}: the groups"
            );
            assert!(!keys.iter().any(|k| k == "skeleton"), "{insights:?}: no loading shape");
            assert!(
                !keys.iter().any(|k| k == "storage-failed"),
                "{insights:?}: no failed card"
            );
        }
    }

    /// The use itself is unknown: the shape while it is read, a failed card with a retry when it did not come, never a
    /// blank figure.
    #[test]
    fn storage_says_loading_and_failed_never_a_blank_figure() {
        let blank = |insights: Insights| {
            keys_of(|s| {
                assert!(crate::frames::settings::scene("DW-0712", s));
                s.settings.drive = Box::new(BoardDrive::new().with_insights(insights));
                s.settings.pages.storage.blank = true;
            })
        };
        let loading = blank(Insights::Loading);
        assert!(loading.iter().any(|k| k == "skeleton"));
        assert!(!loading.iter().any(|k| k == "summary-storage"));
        let failed = blank(Insights::Failed("offline".into()));
        assert!(failed.iter().any(|k| k == "storage-failed-retry"));
        assert!(!failed.iter().any(|k| k == "summary-storage"));
        assert!(failed.iter().any(|k| k == "row-storage-insights"), "the way on stays");
    }
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local {
    /// Renders only (A-storage-loading, A-storage-error): draw the page as if the use was not read.
    pub blank: bool,
}
