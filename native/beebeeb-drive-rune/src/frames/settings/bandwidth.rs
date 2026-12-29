//! Bandwidth, a sub-page of Sync and Finder on the settings kit of variant A (`design/desktop-settings-2026-12/A-bandwidth-*`):
//! Right now (the two live figures), Last 20 hours (the chart, or an empty card), and Limits (Upload limit, Download limit,
//! and on Windows Sync on metered connections). A back button before the title takes it up to Sync (Esc does the same).
//! Every row ends with exactly one thing at -16: a menu or a switch.
//!
//! Not drawn: "Your devices right now" (nothing fills it) and the speed test (hidden by owner ruling). Their data stays in
//! `bandwidth_data` for the lanes that wire them.
//!
//! **Honest states.** A source nothing answers for (no figures at all) shows the page's own shape in grey. Nothing moving
//! is a dash, never "0 B/s". A device that waits on a metered connection says so in a grey notice above the first card.

use crate::shell::app::SettingsPage;
use crate::theme::icons_settings as ic;
use crate::theme::tokens::{radius as rad, Theme};
use crate::ui::kit;
use crate::ui::menu::{self, Entry};
use crate::ui::settings_grid::{
    self as sg, empty_card, group, notice, page, row as grid_row, skeleton, Back, End, Header, Notice, NoticeTone, Row,
    SkelGroup,
};
use crate::ui::skin::{self, Skin};
use crate::State;
use rune::tok::Family;
use rune::{canvas, col, el, row, Align, El, LineCap, Shape, Side, TextStyle, Tx};

use super::bandwidth_data::{limit_label, Bandwidth, Direction, Flow, History, PRESETS, PRESET_LABELS};
use super::drive::{BoardDrive, Control};
use super::{Menu, MenuKind, SettingsUi};

/// Where each limit's menu goes: the point its row marks (the key the menu control of a row carries).
pub const UPLOAD_MENU_AT: &str = "bw-upload-menu-at";
pub const DOWNLOAD_MENU_AT: &str = "bw-download-menu-at";

/// What the live figure says: 24 / 650 on a 26 line, and its unit beside it.
const FIG: TextStyle = TextStyle::new(24.0, 650.0).lh(26.0).tracking(-0.48);
/// The idle figure: a short dash (U+2013) at 11, on the same 26 line.
const FIG_IDLE: TextStyle = TextStyle::new(11.0, 400.0).lh(26.0);
const FIG_UNIT: TextStyle = TextStyle::new(13.0, 400.0).lh(17.0);
/// The chart's axis and its times: the row description's size.
const AXIS: TextStyle = TextStyle::new(12.0, 400.0).lh(15.0);
const TIP: TextStyle = TextStyle::new(11.0, 500.0).family(Family::Mono).lh(15.0);

/// The chart's plot: its height in points, and the box its shape is drawn in (it stretches to the card's width).
const PLOT_H: f32 = 146.0;
const VIEW_W: f32 = 640.0;
const PLOT_TOP: f32 = 4.0;
/// Room for "400 MB" at the right of the plot.
const AXIS_W: f32 = 56.0;
/// A tile's padding and the gaps between its three lines (`A-bandwidth-1440`: the card is 108 high).
const TILE_PAD: f32 = 16.0;

/// The part of the pane a board frame of the old Bandwidth drew. The new page is always the whole page; the old frames
/// keep their ids and show it whole.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Crop {
    #[default]
    Whole,
    Head,
    HeadAndLimits,
    FromDevices,
}

/// What the Bandwidth pane holds between draws.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Held {
    /// The bucket of the chart under the pointer.
    pub tip: Option<usize>,
    /// Set by an old board frame's scene only; the page ignores it.
    pub crop: Crop,
}

/// Show the board frame `frame` on `s`. Every state is reached through what the pane's own controls call.
pub fn scene(s: &mut State, frame: &'static str) {
    let board = BoardDrive::new();
    let (drive, crop) = match frame {
        "DW-0785b" => (board.with_bandwidth_idle(), Crop::Head),
        "DW-0785e" => (board.with_no_traffic_recorded(), Crop::Head),
        "DW-0785f" => (board.with_metered_wait(), Crop::HeadAndLimits),
        "DW-0785" | "DW-0785c" => (board, Crop::Whole),
        // The speed test is not drawn any more; its frames show the page.
        "DW-0786" => (board.with_speed_test_at(0.0), Crop::FromDevices),
        "DW-0786b" => (
            board.with_speed_test_at(super::bandwidth_data::STEP_SECONDS),
            Crop::FromDevices,
        ),
        "DW-0786c" => (
            board.with_speed_test_at(2.0 * super::bandwidth_data::STEP_SECONDS),
            Crop::FromDevices,
        ),
        "DW-0786d" => (
            board
                .with_beebeeb_unreachable()
                .with_speed_test_at(super::bandwidth_data::STEP_SECONDS),
            Crop::FromDevices,
        ),
        _ => (board, Crop::FromDevices),
    };
    s.settings.drive = Box::new(drive);
    super::open_on(s, frame);
    let ui = &mut s.settings;
    ui.bandwidth = Held { tip: None, crop };
    let upload = MenuKind::SpeedLimit(Direction::Upload);
    match frame {
        "DW-0785c" => ui.choose(upload, 1),
        "DW-0785d" => ui.menu = Some(Menu { kind: upload, hot: 1 }),
        _ => {}
    }
}

/// What arrived since the last frame (the speed test's steps). The shell calls it at the start
/// of every frame; while a test runs it asks for another frame, so the steps show without a press.
/// `true` only while Settings is on screen: the figures are read behind the window after every sync, and only Settings
/// draws them (it draws what is held when it opens). And the line in Files that Beebeeb doesn't open at login, when it
/// came or went.
pub fn poll(s: &mut State, seconds: f64, tx: &mut rune::Tx) -> bool {
    s.settings.drive.window_shown(s.shell.main_is_shown());
    let note = s.settings.drive.start_note();
    let (changed, more) = s.settings.drive.pump(seconds);
    let said = s.settings.drive.start_note() != note;
    if s.settings.drive.keep_landed() {
        super::keep::landed(&mut s.settings);
    }
    if more {
        tx.wake_after(std::time::Duration::from_millis(100));
    }
    crate::frames::global::start_off::seen(s);
    let shows = matches!(s.shell.app.screen(), crate::shell::app::Screen::Settings(_));
    // "last change 2 min ago" on Sync and Bandwidth is made from the clock while drawing: words that moved on are a change.
    let line = (shows && matches!(s.settings.pane, super::Pane::Sync | super::Pane::Bandwidth))
        .then(|| s.settings.drive.sync().status);
    let moved = line.is_some() && line != s.settings.pages.bandwidth.line;
    s.settings.pages.bandwidth.line = line;
    (changed && shows) || moved || said
}

/// The index of a direction's limit among the presets. `None`: a limit an older version saved that is not a
/// preset (the menu then checks no row, and the button says the saved limit).
pub fn chosen(ui: &SettingsUi, direction: Direction) -> Option<usize> {
    let bw = ui.drive.bandwidth();
    let limit = match direction {
        Direction::Upload => bw.upload_limit,
        Direction::Download => bw.download_limit,
    };
    PRESETS.iter().position(|preset| *preset == limit)
}

/// Whether the metered switch is on this page: Windows only, and only where something detects a metered network.
fn shows_metered(ui: &SettingsUi) -> bool {
    skin::current() == Skin::Windows && ui.drive.metered_control() && ui.drive.shows(Control::SyncOnMetered)
}

/// Up one level: to Sync and Finder (what Esc does).
fn up(s: &mut State) {
    crate::ui::settings_shell::esc_up(s);
}

pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    let bw = ui.drive.bandwidth();
    let header = Header::new("Bandwidth")
        .description(concat!(
            "What Beebeeb sends and receives on ",
            beebeeb_engine::device_word!(),
            ", and how fast it may go."
        ))
        .back(Back {
            label: SettingsPage::Sync.label(),
            go: up,
        });
    let mut body = Vec::new();
    // Nothing answers for the page (no figures, no history, no words): its own shape in grey.
    if bw.now.is_empty() && bw.history.is_empty() {
        body.push(skeleton(
            &[
                SkelGroup { title: true, rows: 2 },
                SkelGroup { title: true, rows: 3 },
                SkelGroup { title: true, rows: 2 },
            ],
            t,
        ));
        return (page(header, body, t), None);
    }
    if bw.waiting_metered {
        body.push(notice(
            "bw-notice",
            Notice {
                tone: NoticeTone::Grey,
                text: "Waiting for another network. Sync is held while this connection is metered.".into(),
                action: None,
            },
            t,
        ));
    }
    body.push(right_now(&bw, t));
    body.push(last_20_hours(&bw.history, ui.bandwidth.tip, t));
    body.push(limits(&bw, ui, t));
    let overlay = [Direction::Upload, Direction::Download]
        .into_iter()
        .find_map(|direction| limit_menu(ui, direction, t));
    (page(header, body, t), overlay)
}

/// A group's title at 16 with something at its right end (-16), and the card under it.
fn titled(key: &str, title: &str, end: Option<El>, card: El, t: &Theme) -> El {
    let mut head = row()
        .key(format!("{key}-head"))
        .w_full()
        .px(sg::grid::GROUP_INSET)
        .pb(sg::grid::TITLE_TO_CARD)
        .justify_between()
        .center_y()
        .child(
            kit::label(format!("{key}-title"), title, sg::grid::GROUP_TITLE, t.text)
                .role("heading")
                .level(2),
        );
    if let Some(end) = end {
        head = head.child(end);
    }
    col().key(key.to_string()).w_full().child(head).child(card)
}

/// A speed's unit, said in full ("MB/s" is read "megabytes per second").
fn unit_words(unit: &str) -> &str {
    match unit {
        "MB/s" => "megabytes per second",
        "KB/s" => "kilobytes per second",
        "B/s" => "bytes per second",
        other => other,
    }
}

/// A figure and its unit on one baseline.
fn figure(key: &str, value: &str, unit: &str, t: &Theme) -> El {
    let style = if unit.is_empty() { FIG_IDLE } else { FIG };
    let mut line =
        row()
            .key(format!("{key}-line"))
            .items_start()
            .child(kit::label(key.to_string(), value, style, t.text));
    if !unit.is_empty() {
        line = line.child(
            kit::label(format!("{key}-unit"), unit, FIG_UNIT, t.text_tertiary)
                .ml(4.0)
                .mt(7.8),
        );
    }
    line
}

/// One half of Right now: the arrow, the name, the figure (a dash when nothing moves) and what is moving.
fn tile(i: usize, direction: Direction, flow: &Flow, t: &Theme) -> El {
    let icon = match direction {
        Direction::Upload => &ic::ARROW_UP,
        Direction::Download => &ic::ARROW_DOWN,
    };
    let name = direction.label();
    let said = match &flow.speed {
        Some((value, unit)) => format!("{name}, {value} {}. {}", unit_words(unit), flow.says),
        None => format!("{name}, nothing is moving. {}", flow.says),
    };
    let value = match &flow.speed {
        Some((value, unit)) => figure(&format!("fig-{i}"), value, unit, t),
        None => figure(&format!("fig-{i}"), "\u{2013}", "", t),
    };
    row()
        .key(format!("fig-{i}-tile"))
        .role("group")
        .label(said)
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .px(sg::grid::ROW_PAD)
        .py(TILE_PAD)
        .gap(sg::grid::ROW_GAP)
        .items_start()
        .child(
            el().key(format!("fig-{i}-icon-box"))
                .w(sg::grid::ICON)
                .child(kit::glyph(format!("fig-{i}-icon"), icon, sg::grid::ICON, t.text)),
        )
        .child(
            col()
                .key(format!("fig-{i}-text"))
                .grow(1.0)
                .min_w(0.0)
                .child(kit::label(format!("fig-{i}-name"), name, sg::grid::ROW_TITLE, t.text))
                .child(el().key(format!("fig-{i}-value")).mt(10.0).child(value))
                .child(
                    kit::label(
                        format!("fig-{i}-says"),
                        flow.says.clone(),
                        sg::grid::ROW_DESC,
                        t.text_tertiary,
                    )
                    .wrap()
                    .mt(7.0),
                ),
        )
}

/// Right now: the two live figures, side by side in one card; "Syncing" or "Nothing is moving" at the right of the title.
fn right_now(bw: &Bandwidth, t: &Theme) -> El {
    let tiles = row()
        .key("card-0-figs")
        .w_full()
        .child(tile(0, Direction::Upload, &bw.upload, t))
        .child(el().key("card-0-rule").w(sg::grid::DIVIDER_H).fill(t.separator))
        .child(tile(1, Direction::Download, &bw.download, t));
    titled(
        "bw-now",
        "Right now",
        Some(kit::label(
            "bw-now-state",
            bw.now.clone(),
            AXIS,
            t.text_tertiary,
        )),
        group("bw-now-group", None, vec![tiles], None, t),
        t,
    )
}

/// A swatch and a total in the chart's legend.
fn legend(key: &str, direction: Direction, total: &str, t: &Theme) -> El {
    let mut swatch = el().key(format!("{key}-swatch")).size(10.0, 10.0).radius(3.0);
    swatch = match direction {
        Direction::Upload => swatch.fill(t.accent),
        Direction::Download => swatch.fill(t.text_tertiary),
    };
    row()
        .key(key.to_string())
        .gap(6.0)
        .center_y()
        .child(swatch)
        .child(kit::label(
            format!("{key}-words"),
            format!("{} {total}", direction.label()),
            sg::grid::VALUE,
            t.text_tertiary,
        ))
}

/// Last 20 hours: the legend with the totals at the right of the title, and the chart; or an empty card.
fn last_20_hours(h: &History, tip: Option<usize>, t: &Theme) -> El {
    if h.is_empty() {
        return titled(
            "bw-chart",
            "Last 20 hours",
            None,
            empty_card(
                "bw-chart-empty",
                &ic::ACTIVITY,
                "Nothing recorded yet",
                concat!(
                    "Beebeeb records traffic from when it starts syncing on ",
                    beebeeb_engine::device_word!(),
                    "."
                ),
                t,
            ),
            t,
        );
    }
    let legend = row()
        .key("legend")
        .gap(16.0)
        .center_y()
        .child(legend("legend-up", Direction::Upload, &h.up_total, t))
        .child(legend("legend-down", Direction::Download, &h.down_total, t));
    titled(
        "bw-chart",
        "Last 20 hours",
        Some(legend),
        group("bw-chart-group", None, vec![chart(h, tip, t)], None, t),
        t,
    )
}

/// Where bucket `i` of `n` is along the plot (in the box the shape is drawn in).
fn plot_x(i: usize, n: usize) -> f32 {
    i as f32 / (n.max(2) - 1) as f32 * VIEW_W
}

/// Where a value is up the plot: the axis' top is `PLOT_TOP` below the plot's own.
fn plot_y(mb: f32, top_mb: f32) -> f32 {
    PLOT_H - (mb.min(top_mb) / top_mb.max(1.0)) * (PLOT_H - PLOT_TOP)
}

/// The megabytes of an axis mark: "400 MB" at the top, bare figures below it.
fn axis_mark(mb: f32, with_unit: bool) -> String {
    if with_unit {
        format!("{} MB", mb.round())
    } else {
        format!("{}", mb.round())
    }
}

/// The chart: upload (Amber) over download (grey), one axis at the right, the times under it. Hover shows a crosshair and
/// that bucket's time with both amounts. Identity is in the legend's words, never in colour alone.
fn chart(h: &History, tip: Option<usize>, t: &Theme) -> El {
    let n = h.up_mb.len();
    // The canvas is a little larger than the plot, so a line on its edge is not cut.
    const PAD: f32 = 2.0;
    let line = |values: &[f32]| -> Vec<[f32; 2]> {
        values
            .iter()
            .enumerate()
            .map(|(i, v)| [plot_x(i, n) + PAD, plot_y(*v, h.top_mb) + PAD])
            .collect()
    };
    let area = |values: &[f32]| -> Vec<[f32; 2]> {
        let mut points = line(values);
        points.push([VIEW_W + PAD, PLOT_H + PAD]);
        points.push([PAD, PLOT_H + PAD]);
        points
    };
    let mut shape = Shape::new().view_box(VIEW_W + 2.0 * PAD, PLOT_H + 2.0 * PAD);
    // The top, the middle and the floor are rules; the quarters are left out.
    for f in [1.0, 0.5] {
        let y = PLOT_H - f * (PLOT_H - PLOT_TOP) + PAD;
        shape = shape.line([PAD, y], [VIEW_W + PAD, y], 1.0, LineCap::Butt, t.separator);
    }
    shape = shape
        .fill(area(&h.down_mb), t.text_tertiary.alpha(0.14))
        .fill(area(&h.up_mb), t.accent.alpha(0.26))
        .stroke(line(&h.down_mb), 1.5, t.text_tertiary)
        .stroke(line(&h.up_mb), 1.5, t.accent_deep);
    let tip = tip.filter(|i| *i < n);
    if let Some(i) = tip {
        // The crosshair: 3 on, 3 off.
        let x = plot_x(i, n) + PAD;
        let mut y = PLOT_TOP + PAD;
        while y < PLOT_H + PAD {
            shape = shape.line(
                [x, y],
                [x, (y + 3.0).min(PLOT_H + PAD)],
                1.0,
                LineCap::Butt,
                t.text_tertiary,
            );
            y += 6.0;
        }
    }
    // One strip per bucket takes the pointer.
    let mut strips = row()
        .key("chart-strips")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    for i in 0..n {
        strips = strips.child(
            el().key(format!("chart-at-{i}"))
                .grow(1.0)
                .h_full()
                .on_hover(move |s: &mut State| s.settings.bandwidth.tip = Some(i)),
        );
    }
    let mut plot = el()
        .key("chart-plot")
        .w_full()
        .h(PLOT_H)
        .child(
            canvas(shape)
                .key("chart-lines")
                .pin(Some(-PAD), Some(-PAD), Some(-PAD), Some(-PAD)),
        )
        .child(strips);
    if let Some((when, moved)) = tip.and_then(|i| h.tip(i)) {
        plot = plot.child(
            col()
                .key("chart-tip")
                .role("tooltip")
                .label(format!("{when}. {moved}"))
                .pin(Some(8.0), Some(0.0), None, None)
                .py(4.0)
                .px(8.0)
                .radius(rad::MD)
                .fill(t.card)
                .box_shadow(kit::ring(kit::HAIR, t.separator))
                .child(kit::label("chart-tip-when", when, TIP, t.text))
                .child(kit::label("chart-tip-moved", moved, TIP, t.text)),
        );
    }
    let mut times = row().key("chart-x").w_full().pt(8.0).justify_between();
    for (j, mark) in h.marks().into_iter().enumerate() {
        times = times.child(kit::label(format!("chart-x-{j}"), mark, AXIS, t.text_tertiary));
    }
    // The axis marks sit at the right, level with the top, the middle and the floor.
    let mut axis = col()
        .key("chart-axis")
        .w(AXIS_W)
        .h(PLOT_H)
        .items_end()
        .justify_between();
    for (j, mb) in [h.top_mb, h.top_mb / 2.0, 0.0].into_iter().enumerate() {
        axis = axis.child(kit::label(
            format!("chart-y-{j}"),
            axis_mark(mb, j == 0),
            AXIS,
            t.text_tertiary,
        ));
    }
    row()
        .key("chart")
        .role("img")
        .label(format!(
            "Upload and download over the last 20 hours: upload {}, download {}",
            h.up_total, h.down_total
        ))
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .items_start()
        .child(col().key("chart-main").grow(1.0).min_w(0.0).child(plot).child(times))
        .child(axis)
}

/// The Limits group: the two limit menus and, on Windows, the metered switch.
fn limits(bw: &Bandwidth, ui: &SettingsUi, t: &Theme) -> El {
    let pop = |direction: Direction, limit: Option<u32>| {
        let kind = MenuKind::SpeedLimit(direction);
        let (key, icon, at) = match direction {
            Direction::Upload => ("bw-upload", &ic::ARROW_UP, UPLOAD_MENU_AT),
            Direction::Download => ("bw-download", &ic::ARROW_DOWN, DOWNLOAD_MENU_AT),
        };
        let mut r = Row::new(
            icon,
            format!("{} limit", direction.label()),
            End::Menu {
                choice: limit_label(limit),
                menu_at: at.into(),
            },
        );
        if limit.is_some() {
            r = r.description("Sync takes longer while this is lower than your connection");
        }
        super::menu_keys(
            grid_row(key, r, t).on_press(move |s: &mut State| s.settings.toggle_menu(kind)),
            kind,
        )
    };
    let mut rows = vec![
        pop(Direction::Upload, bw.upload_limit),
        pop(Direction::Download, bw.download_limit),
    ];
    if shows_metered(ui) {
        let on = bw.sync_on_metered;
        rows.push(
            grid_row(
                "bw-metered",
                Row::new(
                    &ic::WIFI,
                    "Sync on metered connections",
                    End::Switch { on, enabled: true },
                )
                .description(if on {
                    format!(
                        "Networks {} marks as metered, such as a phone's hotspot",
                        super::source::os_name()
                    )
                } else {
                    format!(
                        "Off: sync waits on networks {} marks as metered",
                        super::source::os_name()
                    )
                }),
                t,
            )
            .on_press(move |s: &mut State| s.settings.drive.set_sync_on_metered(!on)),
        );
    }
    group(
        "bw-limits",
        Some("Limits"),
        rows,
        Some(concat!(
            "For ",
            beebeeb_engine::device_word!(),
            " only. Each device keeps its own limits."
        )),
        t,
    )
}

/// The menu's own keys and presses, one set per direction (a menu's callbacks carry no state).
type PickFn = fn(&mut State, usize, &mut Tx);
type HoverFn = fn(&mut State, usize);

fn pick<const UP: bool>(s: &mut State, i: usize, _: &mut Tx) {
    s.settings.choose(kind_of(UP), i);
}
fn hover<const UP: bool>(s: &mut State, i: usize) {
    s.settings.menu = Some(Menu {
        kind: kind_of(UP),
        hot: i,
    });
}
fn close(s: &mut State, _: &mut Tx) {
    s.settings.menu = None;
}
fn kind_of(up: bool) -> MenuKind {
    MenuKind::SpeedLimit(if up { Direction::Upload } else { Direction::Download })
}

/// A limit's menu, when it is the open one: No limit, then the presets, the current one checked, under its button.
fn limit_menu(ui: &SettingsUi, direction: Direction, t: &Theme) -> Option<El> {
    let kind = MenuKind::SpeedLimit(direction);
    let open = ui.menu.filter(|m| m.kind == kind)?;
    let checked = chosen(ui, direction);
    let entries: Vec<Entry> = PRESET_LABELS
        .into_iter()
        .enumerate()
        .map(|(i, label)| Entry::check(label, label, checked == Some(i)))
        .collect();
    let up = direction == Direction::Upload;
    let (pick, hover): (PickFn, HoverFn) = if up {
        (pick::<true>, hover::<true>)
    } else {
        (pick::<false>, hover::<false>)
    };
    Some(
        menu::menu_compact(
            "menu-0",
            kind.name(),
            136.0,
            &entries,
            Some(open.hot),
            t,
            pick,
            hover,
            close,
        )
        .anchored(kind.anchor(), Side::Bottom, Align::End, 4.0),
    )
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local {
    /// Where sync stood at the last poll, in the words of its line; `None` while neither Sync nor Bandwidth is open.
    line: Option<super::drive::SyncStatus>,
}
