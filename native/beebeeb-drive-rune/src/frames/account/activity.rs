//! Sign-in activity (DW-A77 to DW-A79): sign-ins and security changes with time, country and
//! address; the account's one switch for recording them, and the confirm before it stops.
//!
//! On the settings kit of variant A (`A-activity-*`): the switch row ends at -16, each event is a row ending with its
//! time or date, the periods are groups.
//!
//! Countries by name, never cities; never which files or items were opened.

use crate::theme::tokens::Theme;
use crate::ui::account_form as fm;
use crate::ui::account_set as set;
use crate::ui::kit;
use crate::ui::settings_grid::{
    group, page, row, skeleton, summary_with_symbol, Back, End, Header, Row, SkelGroup, Summary,
};
use crate::State;
use rune::El;
use std::cell::Cell;

use super::form::{self, Form, Problem};
use super::forms::button;
use super::source::{AccountSource, EventKind, Password};
use super::{icons, AccountUi, CodeFor, Dialog};
use crate::ui::account_form::Field;
use crate::ui::account_set::Look;

pub(super) fn event_icon(kind: EventKind) -> &'static rune::Icon {
    match kind {
        EventKind::SignIn => &icons::DEVICE_LAPTOP,
        EventKind::PasskeyAdded => &icons::PASSKEY,
        EventKind::DeviceApproved => &icons::CHECK,
        EventKind::WrongPassword | EventKind::PasswordChanged => &icons::PADLOCK,
        EventKind::AccountCreated => &icons::PEOPLE,
    }
}

/// What a render draws instead of the log (scenes only: a source that answers at once never says either; the pane
/// states of a real source are `state_pane`'s).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shown {
    Log,
    Loading,
    Failed,
}

thread_local! {
    static SHOWN: Cell<Shown> = const { Cell::new(Shown::Log) };
}

/// A scene's switch for what the page draws (A-activity-loading, A-activity-error).
pub(super) fn render_as(shown: Shown) {
    SHOWN.with(|c| c.set(shown));
}

fn back(s: &mut State) {
    super::go(s, "DW-A52");
}

const SUB: &str = "Sign-ins and security changes on your account. Never which files or items you open.";

/// The page's own shape while it loads: the switch row, then a row, then three rows.
const SHAPE: [SkelGroup; 3] = [
    SkelGroup { title: false, rows: 1 },
    SkelGroup { title: false, rows: 1 },
    SkelGroup { title: false, rows: 3 },
];

/// "Couldn't load your sign-in activity", with Try again.
fn failed(t: &Theme) -> El {
    let symbol = rune::el()
        .key("summary-activity-symbol")
        .a11y_hidden()
        .size(40.0, 40.0)
        .center()
        .radius(10.0)
        .fill(t.red.alpha(0.08))
        .box_shadow(kit::ring(kit::HAIR, t.red.alpha(0.30)))
        .child(kit::glyph(
            "summary-activity-mark",
            &crate::theme::icons_settings::WARN_CIRCLE,
            20.0,
            crate::theme::tokens::red_text(t.dark),
        ));
    let retry = crate::ui::view_state::try_again("activity", t).on_press(|s: &mut State| {
        if let Some(source) = s.account.source.as_mut() {
            source.reload(super::Pane::Activity);
        }
    });
    summary_with_symbol(
        "summary-activity",
        Summary {
            symbol: &crate::theme::icons_settings::WARN_CIRCLE,
            title: "Couldn't load your sign-in activity".into(),
            line: "Beebeeb didn't answer.".into(),
            button: Some(retry),
        },
        symbol,
        t,
    )
}

/// "09:12 · Netherlands · 203.0.113.24": the time or date ends the row, the rest is its second line.
fn split_when(when_where: &str) -> (Option<String>, String) {
    match when_where.split_once(" \u{b7} ") {
        Some((when, rest)) => (Some(when.to_string()), rest.to_string()),
        None => (None, when_where.to_string()),
    }
}

pub fn pane(source: &dyn AccountSource, f: &Form, dialog: Option<&Dialog>, t: &Theme) -> (El, Option<El>) {
    let header = Header::new("Sign-in activity").description(SUB).back(Back {
        label: "Security",
        go: back,
    });
    match SHOWN.with(Cell::get) {
        Shown::Loading => return (page(header, vec![skeleton(&SHAPE, t)], t), None),
        Shown::Failed => return (page(header, vec![failed(t)], t), None),
        Shown::Log => {}
    }
    let periods = source.activity();
    let on = periods.is_some();
    let confirm = match dialog {
        // Owner ruling 2026-11-14: a risky action proves the PASSWORD (the board's DW-A78 asks it too): every source
        // gets the password dialog.
        Some(Dialog::Code(CodeFor::StopActivity)) => Some(stop_with_password(f, t)),
        _ => None,
    };
    // A source that cannot stop the recording from here shows it as a value, not as a switch that would not turn.
    let fixed_on = on && !source.can_stop_activity();
    let (end, says) = if fixed_on {
        // This source cannot stop it from here: the row opens the web page that can.
        (End::External, "On. Turn it off on the web")
    } else if on {
        (
            End::Switch {
                on: true,
                enabled: true,
            },
            "On. Turning it off asks for your password",
        )
    } else {
        (
            End::Switch {
                on: false,
                enabled: true,
            },
            "Off. Security alerts still arrive",
        )
    };
    // Turning it off asks first; turning it on starts a new log at once.
    let record = row(
        "row-activity-record",
        Row::new(&icons::ACTIVITY, "Record sign-in activity", end).description(says),
        t,
    )
    .on_press(move |s: &mut State| {
        if fixed_on {
            s.settings.ask(crate::frames::settings::Intent::Web("privacy"));
        } else if on {
            super::ask(s, Dialog::Code(CodeFor::StopActivity));
            form::focus(&mut s.account.form, Some(form::CURRENT_KEY));
        } else if let Some(source) = s.account.source.as_deref_mut() {
            source.start_activity();
        }
    });
    let mut body = vec![group(
        "activity-record",
        None,
        vec![record],
        if fixed_on {
            Some("Opens the privacy page on the web, where recording can be turned off.")
        } else if on {
            Some("Keeps the address and country of each sign-in and security change, so you can see if someone else got in.")
        } else {
            None
        },
        t,
    )];
    match periods {
        None => body.push(crate::ui::settings_grid::empty_card(
            "activity-off",
            &icons::ACTIVITY,
            "Security logging is off",
            "Nothing new is recorded. What was recorded is deleted within 30 days.",
            t,
        )),
        Some(periods) => {
            let last = periods.len();
            for (p, (title, events)) in periods.iter().enumerate() {
                let rows = events
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        // Read as what happened; when ends the row, the country and address are its second line.
                        let (when, rest) = split_when(&e.when_where);
                        let end = when.map_or(End::None, End::Value);
                        row(
                            &format!("row-activity-{p}-{i}"),
                            Row::new(event_icon(e.kind), e.what.clone(), end).description(rest),
                            t,
                        )
                    })
                    .collect();
                body.push(group(
                    &format!("activity-{p}"),
                    Some(title),
                    rows,
                    (p + 1 == last).then_some(
                        "Device names are what each device reports. Something you don't recognise? Change your password and check Devices and sessions.",
                    ),
                    t,
                ));
            }
        }
    }
    (page(header, body, t), confirm)
}

/// "Turn off security logging?" asking the account password (DW-A78, drawn as the board's frame).
fn stop_with_password(f: &Form, t: &Theme) -> El {
    let wrong = f.problem == Some(Problem::WrongPassword);
    let (turn_off, turn_off_b) = button(0, "Turn off", Look::Danger, false, t);
    let (cancel, cancel_b) = button(1, "Cancel", Look::Plain, false, t);
    // The board's field (DW-A78, owner ruling 2026-11-14: the password): "Account password", no icon, no words under
    // it; the red state and its sentence come only after a refusal.
    let field = fm::field(
        0,
        &Field {
            label: "Account password",
            icon: None,
            message: wrong.then_some("Enter your password to confirm it's you."),
            error: wrong,
            input_key: form::CURRENT_KEY,
        },
        &f.current,
        |s: &mut State| &mut s.account.form.current,
        t,
    );
    let title = "Turn off security logging?";
    let paragraph = fm::lead_paragraph(
        "You may not notice if someone else gets into your account.",
        "Nothing new is recorded, and what was recorded is deleted within 30 days. This can't be undone.",
        t,
    );
    let mut turn_off = turn_off
        .label("Turn off, destructive")
        .on_press(super::act(confirm_stop_with_password));
    if !f.current.text.is_empty() {
        turn_off = turn_off.default_button();
    }
    set::dialog_with(
        title,
        440.0,
        title,
        paragraph,
        vec![field],
        vec![
            (turn_off, turn_off_b),
            (
                cancel.on_press(|s: &mut State| {
                    s.account.dialog = None;
                    form::arrive(&mut s.account);
                }),
                cancel_b,
            ),
        ],
        t,
    )
    .modal(false, |s: &mut State| {
        s.account.dialog = None;
        form::arrive(&mut s.account);
    })
}

/// The press of "Turn off": an empty field keeps the dialog open and asks for the password; otherwise the password
/// moves to the source's worker and the dialog closes, the answer coming as a toast (the switch moves with the
/// log read after it).
fn confirm_stop_with_password(ui: &mut AccountUi) -> Option<&'static str> {
    if ui.form.current.text.is_empty() {
        ui.form.problem = Some(Problem::WrongPassword);
        form::focus(&mut ui.form, Some(form::CURRENT_KEY));
        return None;
    }
    let source = ui.source.as_deref_mut()?;
    source.stop_activity_confirmed(Password::from_field(&ui.form.current.text));
    ui.form.current = form::secure();
    ui.form.problem = None;
    ui.dialog = None;
    None
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;
