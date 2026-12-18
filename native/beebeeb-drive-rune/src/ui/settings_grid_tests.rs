//! The grid pinned (index.md "The grid"): on a rendered row the icon starts at 16, the text at 48, every End ends at
//! -16 (a value in front of an arrow at -32), a row is 52 high with a description and 44 without; the column is at
//! most 720 wide, centred, with at least 24 free on each side.

use super::*;
use crate::theme::tokens::theme;
use rune::{Cx, Env, Runtime};

fn view(_: &(), _: &mut Cx<()>) -> El {
    let t = theme(false);
    let r = |slug: &str, end: End, desc: bool| {
        let mut r = Row::new(&ic::GEAR, "Title", end);
        if desc {
            r = r.description("A line");
        }
        row(&format!("row-t-{slug}"), r, &t)
    };
    let rows = vec![
        r("arrow", End::Arrow(None), true),
        r("value-arrow", End::Arrow(Some("5 signed in".into())), true),
        r("external", End::External, true),
        r(
            "switch",
            End::Switch {
                on: true,
                enabled: true,
            },
            true,
        ),
        r(
            "menu",
            End::Menu {
                choice: "System".into(),
                menu_at: "menu-at-t".into(),
            },
            true,
        ),
        r(
            "button",
            End::Button {
                label: "Repair".into(),
                asks: true,
            },
            true,
        ),
        r("value", End::Value("Shown once".into()), false),
        r("more", End::More, false),
        r("none", End::None, false),
    ];
    page(
        Header::new("Security").description("How you sign in."),
        vec![group("group-t-all", Some("All"), rows, Some("A note"), &t)],
        &t,
    )
}

#[test]
fn button_label_is_red_only_in_a_danger_row() {
    let t = theme(false);
    assert_eq!(button_ink(Tone::Danger, &t), danger_ink(&t));
    assert_ne!(button_ink(Tone::Danger, &t), t.text);
    assert_eq!(button_ink(Tone::Normal, &t), t.text);
}

fn at(w: f32, h: f32) -> Runtime<()> {
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new((), view, (w, h), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

fn rect(rt: &Runtime<()>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("no element keyed {key}"))
        .rect
}

fn close(a: f32, b: f32, what: &str) {
    assert!((a - b).abs() < 0.6, "{what}: {a} is not {b}");
}

#[test]
fn a_row_sits_on_the_grid() {
    let rt = at(1216.0, 900.0);
    let col = rect(&rt, "set-col");
    close(col[2], grid::COLUMN_MAX, "column width");
    for slug in [
        "arrow",
        "value-arrow",
        "external",
        "switch",
        "menu",
        "button",
        "value",
        "more",
        "none",
    ] {
        let key = format!("row-t-{slug}");
        let (row, icon, text, end) = (
            rect(&rt, &key),
            rect(&rt, &format!("{key}-icon-box")),
            rect(&rt, &format!("{key}-text")),
            rect(&rt, &format!("{key}-end")),
        );
        close(icon[0] - row[0], 16.0, &format!("{slug}: icon starts"));
        close(text[0] - row[0], 48.0, &format!("{slug}: text starts"));
        close(
            row[0] + row[2] - (end[0] + end[2]),
            16.0,
            &format!("{slug}: end ends at -16"),
        );
        let want = if slug == "value" || slug == "more" || slug == "none" {
            44.0
        } else {
            52.0
        };
        close(row[3], want, &format!("{slug}: height"));
    }
    // A value in front of an arrow ends at -32: 8 space, the arrow 8 wide, 16.
    let row = rect(&rt, "row-t-value-arrow");
    let value = rect(&rt, "row-t-value-arrow-value");
    let arrow = rect(&rt, "row-t-value-arrow-arrow");
    close(
        row[0] + row[2] - (value[0] + value[2]),
        32.0,
        "a value before an arrow ends at -32",
    );
    close(row[0] + row[2] - (arrow[0] + arrow[2]), 16.0, "the arrow ends at -16");
}

#[test]
fn the_column_is_centred_and_never_wider_than_720() {
    // 1440: sidebar 224, the rest 1216.
    let rt = at(1216.0, 900.0);
    let col = rect(&rt, "set-col");
    close(col[2], 720.0, "column at 1440");
    close(col[0], (1216.0 - 720.0) / 2.0, "centred at 1440");
    // 960: 736 left of the sidebar, 24 free each side.
    let rt = at(960.0 - grid::SIDEBAR_W, 640.0);
    let col = rect(&rt, "set-col");
    assert!(col[2] <= 720.0 + 0.5, "column {}", col[2]);
    assert!(col[0] >= 24.0 - 0.5, "free left {}", col[0]);
    assert!(960.0 - grid::SIDEBAR_W - (col[0] + col[2]) >= 24.0 - 0.5, "free right");
    close(col[0], 24.0, "the column fills the room at 960");
}

#[test]
fn the_page_spaces_match_the_spec() {
    let rt = at(1216.0, 900.0);
    let title = rect(&rt, "set-title");
    close(title[1], grid::PAGE_TOP, "28 above the title");
    let title_box = rect(&rt, "group-t-all-title");
    let card = rect(&rt, "group-t-all-card");
    close(
        card[1] - (title_box[1] + title_box[3]),
        8.0,
        "8 from group title to card",
    );
    let note = rect(&rt, "group-t-all-note");
    close(note[1] - (card[1] + card[3]), 8.0, "8 from card to note");
}
