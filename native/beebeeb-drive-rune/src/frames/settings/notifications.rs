//! Notifications (DW-0750, NTF-01..13) on the settings kit of variant A (`design/desktop-settings-2026-12/A-notifications-*`):
//! one card with Allow notifications and Recent notifications, Security, then the account's and this Mac's sync
//! switches, each row ending with one thing (a switch, a value, an arrow) at -16 (-32 before an arrow). Notifications
//! turned off for Beebeeb in the OS (DW-0750b): a notice with "Open System Settings", the choices kept and dimmed.
//! What could not be read or confirmed is a grey notice above the first card, with "Try again".

use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::button::{self, ButtonState, Size, Variant};
use crate::ui::settings_grid::{group, notice, page, row, skeleton, End, Header, Notice, NoticeTone, Row, SkelGroup};
use crate::ui::settings_notice as notices;
use crate::ui::view_state::try_again;
use crate::State;
use rune::El;

use super::source::ReadState;
use super::{Intent, SettingsUi};

/// What is drawn of the account could not be confirmed with Beebeeb (a change or a mark failed, and so did the
/// read after it): said over the pane, with "Try again". Also Recent notifications' words.
pub const UNCONFIRMED: &str = "Couldn't check with Beebeeb. What's shown here may be out of date.";
/// The account's switches could not be read: the rows say so, and this offers the way to ask again. Nothing
/// about the other switches: whether they can be pressed is theirs to show.
pub const NOT_READ: &str = "Couldn't load your account's alerts.";
/// Under Security: these have no switch, and no pop-up.
pub const SECURITY_NOTE: &str = concat!("They don't pop up on ", beebeeb_engine::device_word!(), ".");
/// Under the account's switches: where what they switch arrives.
pub const FOR_YOUR_PHONE: &str = "These are alerts from the Beebeeb app on your phone.";
/// What the source's toasts about the account's notifications say. They are these panes' own: drawn only over
/// Notifications and Recent notifications (`super::poll`), each as what it is ([`toast_worked`]).
pub const SAVED: &str = "Notification setting updated";
/// Beebeeb refused, or the check after an unknown result shows the switch as it was.
pub const NOT_SAVED: &str = "Couldn't change the notification setting. Nothing changed.";
/// A timeout, a transport error mid-flight, or an unreadable 2xx: the change may have landed. Over when the
/// check is: its answer is said in its place ([`SAVED`], [`NOT_SAVED`]), or the pane says it could not check.
pub const UNKNOWN: &str = "Couldn't confirm the change. Checking what the server has.";
pub const PC_NOT_SAVED: &str = concat!(
    "Couldn't save the notification setting on ",
    beebeeb_engine::device_word!(),
    "."
);
/// A read failed. The panes say that themselves (the rows, Recent's card, [`NOT_READ`] over the pane), so this
/// is drawn only where nothing else changes: "Try again" pressed under [`UNCONFIRMED`], and failing again.
pub const NOT_LOADED: &str = "Couldn't load your notifications. Try again in a moment.";
pub const NOT_MARKED: &str = "Couldn't mark your notifications as seen.";
pub const STILL_SAVING: &str = "Still saving the last change. Try again in a moment.";

/// Whether a toast of these panes says something worked. `None`: not one of theirs (another pane's sentence
/// that landed late): drawn as that pane draws it.
pub fn toast_worked(words: &str) -> Option<bool> {
    match words {
        SAVED => Some(true),
        NOT_SAVED | UNKNOWN | PC_NOT_SAVED | NOT_LOADED | NOT_MARKED | STILL_SAVING => Some(false),
        _ => None,
    }
}

/// What stands over the Notifications pane: an account row whose switch was not read and no answer on its way
/// ([`NOT_READ`]), or switches that are drawn but could not be confirmed ([`UNCONFIRMED`]).
pub fn standing(source: &dyn super::source::SettingsSource) -> Option<&'static str> {
    let not_read = source
        .notifications()
        .groups
        .iter()
        .enumerate()
        .any(|(g, (_, alerts))| {
            source.alerts_state(g) != ReadState::Loading && alerts.iter().any(|alert| alert.on.is_none())
        });
    if not_read {
        Some(NOT_READ)
    } else if source.notifications_unconfirmed() {
        Some(UNCONFIRMED)
    } else {
        None
    }
}

/// Ask Beebeeb again. What the last toast said is over: the answer says what is so now.
pub(super) fn ask_again(s: &mut State) {
    s.settings.toast = None;
    s.settings.source.reload_notifications();
}

/// The standing notice as the page draws it, grey, above the first card, with "Try again" (NTF-12).
pub(super) fn standing_notice(words: &'static str, t: &Theme) -> El {
    let text = if words == NOT_READ {
        concat!(
            "Couldn't load your account's alerts. The alerts on ",
            beebeeb_engine::device_word!(),
            " still work."
        )
    } else {
        words
    };
    notice(
        "notice",
        Notice {
            tone: NoticeTone::Grey,
            text: text.into(),
            action: Some(try_again("notice", t).on_press(ask_again)),
        },
        t,
    )
}

/// What is said over Notifications and Recent notifications, at the bottom where the toast sits: the toast of the
/// last thing that was done, the settings toast when it worked, the failure toast when it did not. `standing` (what
/// the pane could not read or confirm) is drawn by the page itself, above its first card; here it only decides
/// whether a "could not load" toast is still news. Keys: `toast-0` (`toast-0-line`, `toast-0-text`).
pub fn said_over(ui: &SettingsUi, standing: Option<&'static str>, t: &Theme) -> Option<El> {
    // Something that was not done is never drawn with the mark of a thing that worked.
    ui.toast
        .filter(|words| *words != NOT_LOADED || standing == Some(UNCONFIRMED))
        .map(|words| match toast_worked(words) {
            Some(false) => notices::standing("toast-0", words, None, 0, t),
            _ => notices::toast_on(0, words, 0, t),
        })
}

/// A row's description is one line with no full stop: the source's "...synced. Off by default" says its first part.
fn one_line(says: &str) -> String {
    says.split(". ")
        .next()
        .unwrap_or(says)
        .trim_end_matches('.')
        .to_string()
}

fn slug(words: &str) -> String {
    let mut out = String::new();
    for c in words.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// The symbol of the account's and this Mac's sync alerts, as the board draws them.
fn alert_icon(group: usize, index: usize) -> &'static rune::Icon {
    const ACCOUNT: [&rune::Icon; 3] = [&ic::PEOPLE, &ic::DOCUMENT, &ic::DATABASE];
    const SYNC: [&rune::Icon; 3] = [&ic::COPY, &ic::CHECK, &ic::DOWNLOAD_TRAY];
    let set: &[&rune::Icon] = match group {
        0 => &ACCOUNT,
        1 => &SYNC,
        _ => &[],
    };
    set.get(index).copied().unwrap_or(&ic::BELL)
}

/// The page's own shape while the switches are asked for.
const SHAPE: [SkelGroup; 4] = [
    SkelGroup { title: false, rows: 2 },
    SkelGroup { title: false, rows: 1 },
    SkelGroup { title: false, rows: 3 },
    SkelGroup { title: false, rows: 3 },
];

pub fn pane(ui: &SettingsUi, t: &Theme) -> (El, Option<El>) {
    let n = ui.source.notifications();
    let header = Header::new("Notifications").description(concat!(
        "What Beebeeb tells you about on ",
        beebeeb_engine::device_word!(),
        "."
    ));
    // Nothing of the account's alerts is known and every read is out: the page's own shape in grey.
    let loading = !n.groups.is_empty()
        && n.groups.iter().enumerate().all(|(g, (_, alerts))| {
            ui.source.alerts_state(g) == ReadState::Loading && alerts.iter().all(|a| a.on.is_none())
        });
    if loading {
        return (page(header, vec![skeleton(&SHAPE, t)], t), said_over(ui, None, t));
    }
    let standing = standing(&*ui.source);
    let mut body: Vec<El> = Vec::new();
    if let Some(words) = standing {
        body.push(standing_notice(words, t));
    }

    let recent = Row::new(
        &ic::INBOX,
        "Recent notifications",
        End::Arrow((n.new_recent > 0).then(|| format!("{} new", n.new_recent))),
    )
    .description("Sign-ins, security changes and shares");
    let recent = row("row-notifications-recent", recent, t).on_press(|s: &mut State| super::go(s, "DW-0791"));
    if n.allowed_in_windows {
        let on = n.allow;
        let allow = row(
            "row-notifications-allow",
            Row::new(&ic::BELL, "Allow notifications", End::Switch { on, enabled: true })
                .description(format!("Also controlled in {}", super::source::settings_app())),
            t,
        )
        .on_press(move |s: &mut State| {
            s.settings.toast = None;
            s.settings.source.set_allow_notifications(!on)
        });
        body.push(group(
            "group-notifications-app",
            None,
            vec![allow, recent],
            Some("No marketing, ever."),
            t,
        ));
    } else {
        // Beebeeb cannot turn them back on itself: the one action opens the OS's settings (Windows Settings, System Settings).
        let open = button::button(
            button::keys("notifications-open-os"),
            &format!("Open {}", super::source::settings_app()),
            None,
            Variant::Secondary,
            Size::Md,
            ButtonState::Enabled,
            t,
        )
        .on_press(|s: &mut State| s.settings.ask(Intent::OpenWindowsNotificationSettings));
        body.push(notice(
            "notice-off",
            Notice {
                tone: NoticeTone::Error,
                text: format!(
                    "Notifications are off. Turned off for Beebeeb in {}. {} shows none until they're on.",
                    super::source::settings_app(),
                    beebeeb_engine::device_word_cap!()
                ),
                action: Some(open),
            },
            t,
        ));
        body.push(group("group-notifications-app", None, vec![recent], None, t));
    }

    // Nothing raises a pop-up for these on this computer (Beebeeb pushes them to a phone); what reaches it is the
    // entry in Recent notifications, so the row says that and promises nothing else.
    body.push(group(
        "group-notifications-security",
        Some("Security"),
        vec![row(
            "row-notifications-security",
            Row::new(&ic::SHIELD, "New sign-ins and security changes", End::None)
                .description("Listed in Recent notifications"),
            t,
        )],
        Some(SECURITY_NOTE),
        t,
    ));

    for (g, (title, alerts)) in n.groups.iter().enumerate() {
        // A row whose switch is not read (`on` is `None`: on its way, or the read failed) holds its place, so
        // nothing below it moves when the answer lands, but no switch is drawn: there is no value to draw, and
        // nothing to press. The source only chooses the words; a source that says nothing reads as failed.
        let reading = ui.source.alerts_state(g) == ReadState::Loading;
        let rows = alerts
            .iter()
            .enumerate()
            .map(|(i, alert)| {
                let key = format!("row-notifications-{g}-{}", slug(&alert.title));
                let icon = alert_icon(g, i);
                let says = one_line(&alert.says);
                let Some(on) = alert.on else {
                    let words = if reading { "Loading\u{2026}" } else { "Couldn't load" };
                    return row(
                        &key,
                        Row::new(icon, alert.title.clone(), End::Value(words.into())).description(says),
                        t,
                    );
                };
                let r = row(
                    &key,
                    Row::new(
                        icon,
                        alert.title.clone(),
                        End::Switch {
                            on,
                            enabled: n.allowed_in_windows,
                        },
                    )
                    .description(says),
                    t,
                );
                if n.allowed_in_windows {
                    // What the last toast said is over with this press: its own answer is said next.
                    r.on_press(move |s: &mut State| {
                        s.settings.toast = None;
                        s.settings.source.set_alert(g, i, !on)
                    })
                } else {
                    r
                }
            })
            .collect();
        // The account's switches are what Beebeeb pushes to a phone; this computer registers for none, so the
        // group says where they arrive.
        let note = (g == 0).then_some(FOR_YOUR_PHONE);
        let grp = group(&format!("group-notifications-{g}"), Some(title), rows, note, t);
        // Off in the OS: the choices stay, dimmed, so nothing is lost when they come back.
        body.push(if n.allowed_in_windows { grp } else { grp.opacity(0.45) });
    }
    (page(header, body, t), said_over(ui, standing, t))
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;
