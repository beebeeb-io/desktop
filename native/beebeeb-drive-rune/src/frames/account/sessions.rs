//! Devices and sessions (DEV-01..DEV-04), a sub-page of Security on the settings kit of variant A
//! (`design/desktop-settings-2026-12/A-devices-*`): this Mac first, then the other devices, each row ending with
//! "Sign out…" at -16, and the red row "Sign out everywhere else". The two confirms (DW-A56) are as before.
//!
//! Loading, empty (only this Mac) and error follow index.md "Dialogs, menus, states". The window shows the loading and
//! error states of a source that reads from Beebeeb itself through `state_page` (for the lane's `state_pane`); the
//! board's scenes draw them through [`render_as`].

use std::cell::Cell;

use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::account_set::{self as set, Look, Size};
use crate::ui::kit;
use crate::ui::settings_grid::{empty_card, grid, group, page, row, skeleton, Back, End, Header, Row, SkelGroup};
use crate::ui::skin::{self, Skin};
use crate::State;
use rune::{col, El};

use super::source::{AccountSource, DeviceKind, PaneState, Session};
use super::{icons, Dialog};

/// The key focus goes to when a confirm's opener went with its row: the back button, always there.
const FALLBACK: &str = "set-back";
/// The key of the "Sign out everywhere else" row.
const ALL: &str = "dev-all";

/// What a scene draws instead of the list (the window's own states come from the source, `state_page`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RenderAs {
    List,
    Loading,
    Failed,
}

thread_local! {
    /// Renders only (`scenes/sessions.rs`). Per thread, so a test that sets it cannot change another's page.
    static RENDER: Cell<RenderAs> = const { Cell::new(RenderAs::List) };
    /// Renders only (A-devices-toast): the failure toast over the list, as the window lays it when the source holds one.
    static TOAST: Cell<bool> = const { Cell::new(false) };
}

/// A scene's switch for the loading and error pages.
pub(super) fn render_as(what: RenderAs) {
    RENDER.with(|c| c.set(what));
}

/// A scene's switch for the toast "Couldn't sign out Anna's iPhone" with Try again.
pub(super) fn render_toast(on: bool) {
    TOAST.with(|c| c.set(on));
}

/// "Mac" or "PC": index.md says "Mac" reads "PC" on Windows.
fn this_word() -> &'static str {
    match skin::current() {
        Skin::Mac => "Mac",
        Skin::Windows => "PC",
    }
}

fn device_icon(kind: DeviceKind) -> &'static rune::Icon {
    match kind {
        DeviceKind::Laptop => &icons::DEVICE_LAPTOP,
        DeviceKind::Phone => &icons::DEVICE_PHONE,
        DeviceKind::CommandLine => &icons::TERMINAL,
        DeviceKind::Browser => &icons::GLOBE,
    }
}

/// The country the way the page says it: the two letters the server sends, spelled out when the page knows them.
fn country(code: &str) -> String {
    match code {
        "NL" => "Netherlands",
        "DE" => "Germany",
        "BE" => "Belgium",
        "FR" => "France",
        "GB" => "United Kingdom",
        "IE" => "Ireland",
        "ES" => "Spain",
        "IT" => "Italy",
        "AT" => "Austria",
        "CH" => "Switzerland",
        "SE" => "Sweden",
        "DK" => "Denmark",
        "NO" => "Norway",
        "FI" => "Finland",
        "PL" => "Poland",
        "PT" => "Portugal",
        "US" => "United States",
        "CA" => "Canada",
        other => other,
    }
    .to_string()
}

fn back() -> Back {
    Back {
        label: "Security",
        go: |s: &mut State| super::go(s, "DW-A52"),
    }
}

fn header() -> Header<'static> {
    Header::new("Devices and sessions")
        .description("Every device that is signed in to your account.")
        .back(back())
}

/// What a device says under its name: the apps, the country, and when it was last active.
fn says(session: &Session) -> String {
    let last = if session.this_device && session.last_active == "now" {
        "active now".to_string()
    } else {
        session.last_active.clone()
    };
    let place = country(session.country.trim());
    [session.apps.as_str(), place.as_str(), last.as_str()]
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" \u{00B7} ")
}

/// The loading page: its own shape in grey, the title there at once. This Mac, then the other devices.
fn loading_page(t: &Theme) -> El {
    page(
        header(),
        vec![skeleton(
            &[SkelGroup { title: false, rows: 1 }, SkelGroup { title: false, rows: 4 }],
            t,
        )],
        t,
    )
}

/// The error page: replaces only what did not load, with Try again.
fn failed_page(t: &Theme) -> El {
    let r = row(
        "dev-failed",
        Row::new(
            &ic::WARN_CIRCLE,
            "Couldn't load your devices",
            End::Button {
                label: "Try again".into(),
                asks: false,
            },
        )
        .description("Beebeeb didn't answer."),
        t,
    )
    .on_press(|s: &mut State| {
        if let Some(source) = s.account.source.as_mut() {
            source.reload(super::Pane::Sessions);
        }
    });
    page(header(), vec![group("dev-error", None, vec![r], None, t)], t)
}

/// The page for a source that is still reading, or that could not read: `None` for any other state.
pub fn state_page(state: PaneState, t: &Theme) -> Option<El> {
    match state {
        PaneState::Loading => Some(loading_page(t)),
        PaneState::Failed => Some(failed_page(t)),
        _ => None,
    }
}

/// The pane, and the confirm over it when one is open.
pub fn pane(source: &dyn AccountSource, dialog: Option<&Dialog>, t: &Theme) -> (El, Option<El>) {
    match RENDER.with(Cell::get) {
        RenderAs::Loading => return (loading_page(t), None),
        RenderAs::Failed => return (failed_page(t), None),
        RenderAs::List => {}
    }
    let sessions = source.sessions();
    let confirm = match dialog {
        Some(Dialog::SignOutDevice(id)) => sessions
            .iter()
            .filter(|s| !s.this_device)
            .enumerate()
            .find(|(_, s)| s.id == *id)
            .map(|(n, s)| device_confirm(s, n, t)),
        Some(Dialog::SignOutElsewhere) => Some(elsewhere_confirm(t)),
        _ => None,
    };
    let word = this_word();
    let mut body = Vec::new();
    let mine: Vec<El> = sessions
        .iter()
        .filter(|s| s.this_device)
        .map(|s| {
            row(
                "dev-this",
                Row::new(device_icon(s.kind), s.name.clone(), End::Value(format!("This {word}"))).description(says(s)),
                t,
            )
        })
        .collect();
    if !mine.is_empty() {
        body.push(group("this", Some(&format!("This {word}")), mine, None, t));
    }
    let others: Vec<&Session> = sessions.iter().filter(|s| !s.this_device).collect();
    if others.is_empty() {
        let title = rune::el()
            .key("others-title-box")
            .w_full()
            .px(grid::GROUP_INSET)
            .pb(grid::TITLE_TO_CARD)
            .child(
                kit::label("others-title", "Other devices", grid::GROUP_TITLE, t.text)
                    .role("heading")
                    .level(2),
            );
        body.push(col().key("others").w_full().child(title).child(empty_card(
            "others-empty",
            device_icon(DeviceKind::Laptop),
            &format!("Only this {word}"),
            "When you sign in somewhere else, that device shows up here.",
            t,
        )));
    } else {
        let rows = others
            .iter()
            .enumerate()
            .map(|(n, session)| {
                let id = session.id.clone();
                let open = id.clone();
                let r = row(
                    &format!("dev-{n}"),
                    Row::new(
                        device_icon(session.kind),
                        session.name.clone(),
                        End::Button {
                            label: "Sign out".into(),
                            asks: true,
                        },
                    )
                    .description(says(session)),
                    t,
                )
                .label(format!("Sign out {}, {}", session.name, says(session)))
                .on_press(move |s: &mut State| super::confirm_device(s, open.clone()));
                // Delete on the row asks the same confirm as pressing it. A device has no rename and no menu here.
                super::row_keys(r, move |s: &mut State, k| {
                    k == super::RowKey::Remove && {
                        super::confirm_device(s, id.clone());
                        true
                    }
                })
            })
            .collect();
        body.push(group("others", Some("Other devices"), rows, None, t));
        let all = row(
            ALL,
            Row::new(
                &ic::SIGN_OUT,
                "Sign out everywhere else",
                End::Button {
                    label: "Sign out".into(),
                    asks: true,
                },
            )
            .description(format!("Every device except this {word}"))
            .danger(),
            t,
        )
        .on_press(|s: &mut State| s.account.dialog = Some(Dialog::SignOutElsewhere));
        body.push(group("everywhere", None, vec![all], None, t));
    }
    let mut view = page(header(), body, t);
    if TOAST.with(Cell::get) && confirm.is_none() {
        view = view.child(toast(t));
    }
    (view, confirm)
}

/// The failure toast of A-devices-toast, laid where the window lays the source's toast (render-only).
fn toast(t: &Theme) -> El {
    use crate::ui::toast::{self, Lead};
    let action = crate::ui::button::button(
        crate::ui::button::keys("toast-action"),
        "Try again",
        None,
        crate::ui::button::Variant::Secondary,
        crate::ui::button::Size::Md,
        crate::ui::button::ButtonState::Enabled,
        t,
    );
    rune::row()
        .key("toast-line")
        .pin(None, None, Some(0.0), Some(toast::SETTINGS_INSET))
        .justify_center()
        .child(toast::settings_toast(
            "toast",
            "Couldn't sign out Anna's iPhone",
            Lead::Warn,
            true,
            Some(action),
            t,
        ))
}

/// The dialog's two buttons.
fn foot(action: &str, name: String, t: &Theme, confirmed: impl Fn(&mut State) + 'static) -> Vec<(El, bool)> {
    vec![
        (
            set::button("btn-0", action, None, Look::Danger, Size::Medium, false, t)
                // Announced with what it ends, and as destructive.
                .label(format!("{name}, destructive"))
                .on_press(confirmed),
            false,
        ),
        (
            // Enter is Cancel: the safe choice.
            set::button("btn-1", "Cancel", None, Look::Plain, Size::Medium, false, t)
                .default_button()
                .on_press(|s: &mut State| s.account.dialog = None),
            true,
        ),
    ]
}

/// Sign out one device (DW-A56). Honest about timing: a revoked session ends the next time
/// the app talks to the server, not instantly on the device.
///
/// The opener is the device's row (`dev-<n>`). Once the device is signed out its row is gone and the next device's row
/// has that key: focus goes there, else to the back button.
fn device_confirm(session: &Session, n: usize, t: &Theme) -> El {
    let apps = if session.apps_sentence.contains(" and ") {
        session.apps_sentence.clone()
    } else {
        "The Beebeeb apps".into()
    };
    let id = session.id.clone();
    let card = set::dialog(
        &format!("Sign out {}?", session.name),
        440.0,
        &format!("Sign out {}?", session.name),
        &format!(
            "{apps} on that device are signed out the next time they contact Beebeeb. Files already downloaded on that device can stay readable there until they are removed."
        ),
        Vec::new(),
        foot("Sign out", format!("Sign out {}", session.name), t, move |s: &mut State| {
            if let Some(source) = s.account.source.as_mut() {
                source.sign_out_device(&id);
            }
            s.account.dialog = None;
        }),
        t,
    );
    super::modal_back(card, &format!("dev-{n}"), FALLBACK, |s: &mut State| {
        s.account.dialog = None
    })
}

/// Sign out every device but this one: the same confirm, in the plural. Its opener goes once nothing else is signed in.
fn elsewhere_confirm(t: &Theme) -> El {
    let card = set::dialog(
        "Sign out everywhere else?",
        440.0,
        "Sign out everywhere else?",
        "The Beebeeb apps on your other devices are signed out the next time they contact Beebeeb. Files already downloaded on those devices can stay readable there until they are removed.",
        Vec::new(),
        foot("Sign out", "Sign out everywhere else".into(), t, |s: &mut State| {
            if let Some(source) = s.account.source.as_mut() {
                source.sign_out_everywhere_else();
            }
            s.account.dialog = None;
        }),
        t,
    );
    super::modal_back(card, ALL, FALLBACK, |s: &mut State| s.account.dialog = None)
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;
