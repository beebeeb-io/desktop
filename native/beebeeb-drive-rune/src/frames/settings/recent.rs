//! Recent notifications (DW-0791, RCN-01..03) on the settings kit of variant A
//! (`design/desktop-settings-2026-12/A-recent-*`): the account's recent alerts by day, each row ending with "New" before
//! the time (when it has not been seen) and an arrow; nothing to show (an empty card); not read (an error notice with
//! "Try again"); loading (the page's shape in grey). Leaving the page marks the alerts seen (the source's
//! `mark_recent_seen`, called by the lane), so "New" is gone the next time.

use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::settings_grid::{
    empty_card, group, notice, page, row, skeleton, Back, End, Header, Notice, NoticeTone, Row, SkelGroup,
};
use crate::ui::view_state::try_again;
use crate::State;

use rune::El;

use super::source::{AlertKind, ReadState};
use super::SettingsUi;

/// The page's own shape while the alerts are asked for.
const SHAPE: [SkelGroup; 3] = [
    SkelGroup { title: false, rows: 2 },
    SkelGroup { title: false, rows: 1 },
    SkelGroup { title: false, rows: 1 },
];

fn up(s: &mut State) {
    super::go(s, "DW-0750");
}

pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    let header = Header::new("Recent notifications")
        .description("Recent alerts from your account.")
        .back(Back {
            label: "Notifications",
            go: up,
        });
    let days = ui.source.recent_alerts();
    // Not read: an empty list would be a statement about the account that nobody checked.
    match ui.source.recent_state() {
        ReadState::Ready => {}
        ReadState::Loading => {
            return (
                page(header, vec![skeleton(&SHAPE, t)], t),
                super::notifications::said_over(ui, None, t),
            );
        }
        ReadState::Failed => {
            let failed = notice(
                "recent-failed",
                Notice {
                    tone: NoticeTone::Error,
                    // Only what holds in every way this is reached (a mark may have been taken for some of them).
                    text: "Couldn't load your notifications. There may be alerts that aren't shown here.".into(),
                    action: Some(try_again("recent-failed", t).on_press(super::notifications::ask_again)),
                },
                t,
            );
            return (
                page(header, vec![failed], t),
                super::notifications::said_over(ui, None, t),
            );
        }
    }
    // Read, but a later change could not be confirmed: the list stays, and above it the page says it may be out of date.
    let standing = ui
        .source
        .notifications_unconfirmed()
        .then_some(super::notifications::UNCONFIRMED);
    let mut body: Vec<El> = Vec::new();
    if let Some(words) = standing {
        body.push(super::notifications::standing_notice(words, t));
    }
    if days.is_empty() {
        body.push(empty_card(
            "recent-empty",
            &ic::INBOX,
            "No notifications",
            "When something needs your attention, a new device sign-in, a share or a storage warning, it shows up here.",
            t,
        ));
        return (page(header, body, t), super::notifications::said_over(ui, standing, t));
    }
    for (l, (day, alerts)) in days.iter().enumerate() {
        let rows = alerts
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let icon = match a.kind {
                    AlertKind::SignIn => &ic::LAPTOP,
                    AlertKind::Share => &ic::PEOPLE,
                    AlertKind::Request => &ic::FOLDER,
                    AlertKind::Security => &ic::SHIELD,
                };
                // "New" before the time, in the one value in front of the arrow.
                let when = if a.new {
                    format!("New \u{b7} {}", a.time)
                } else {
                    a.time.clone()
                };
                let name = if a.new {
                    format!("New. {}", a.title)
                } else {
                    a.title.clone()
                };
                let leads_to = super::frame_of(a.leads_to);
                row(
                    &format!("row-recent-{l}-{i}"),
                    Row::new(icon, a.title.clone(), End::Arrow(Some(when))).description(a.says.clone()),
                    t,
                )
                .label(format!("{name}. {} {day}, {}", a.says, a.time))
                .on_press(move |s: &mut State| super::go(s, leads_to))
            })
            .collect();
        body.push(group(&format!("group-recent-{l}"), Some(day), rows, None, t));
    }
    (page(header, body, t), super::notifications::said_over(ui, standing, t))
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;
