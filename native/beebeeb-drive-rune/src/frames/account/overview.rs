//! Account (DW-A51), ONE page on the settings kit of variant A (`design/desktop-settings-2026-12/A-account-*`): the plan
//! card with the plan's facts on the page itself (the plan dialog is gone), Your details, the Beebeeb apps on this
//! computer, Privacy and data, and last Sign out and delete. Every row ends with exactly one thing (an arrow, a
//! button, the browser, or a value) at -16 (-32 for a value before an arrow); a row that does something is ONE control.
//!
//! **Honest states.** A row either works or is not drawn: Name and Sign-in email are links only while something
//! answers for their pages (else the value alone); the sign-out rows only where the source can sign out ("Sign out of
//! all Beebeeb apps" only with another Beebeeb app signed in on this computer). Loading, failed and ended are the
//! page's own states ([`state`]); offline and "Deletion cancelled" are a notice above the first card.

use std::cell::Cell;

use crate::frames::settings::Intent;
use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::button::{self, ButtonState, Variant};
use crate::ui::kit;
use crate::ui::settings_grid::{
    group, notice, page as grid_page, row, skeleton, summary, summary_with_symbol, End, Header, Notice, NoticeTone,
    Row, SkelGroup, Summary,
};
use crate::State;
use rune::{el, row as hrow, El};

use super::kept_keys;
use super::sign_out::{self, SigningOut};
use super::source::{AccountSource, Deletion, PaneState, Plan, ProductKind, ProductState};
use super::{plan, Dialog, Pane};

/// What Account says of itself: its notices and states are these words, nowhere else.
const OFFLINE: &str = "Can't reach Beebeeb. What's shown here may be out of date.";
const CANCELLED: &str =
    "Deletion cancelled. Your account is as it was. Nothing was deleted. We sent an email to say so.";

/// A frozen account, named where the account is shown: what Beebeeb refuses then, and who to ask.
const FROZEN: &str =
    "This account is frozen, so uploads, sharing and permanent deletes are refused. Contact support@beebeeb.io.";

thread_local! {
    /// Renders only (`scenes/account.rs`): draw the page as for a source that cannot reach Beebeeb, in a state that is not
    /// its content, or with the cancelled-deletion notice. Per thread, so a test that sets it cannot change another's page.
    static RENDER: Cell<Render> = const { Cell::new(Render { offline: false, state: None, cancelled: false }) };
}

#[derive(Clone, Copy)]
struct Render {
    offline: bool,
    state: Option<PaneState>,
    cancelled: bool,
}

/// A scene's switch: what the next render draws instead of what the source says.
pub(super) fn render_as(offline: bool, state: Option<PaneState>, cancelled: bool) {
    RENDER.with(|c| {
        c.set(Render {
            offline,
            state,
            cancelled,
        })
    });
}

/// This page's own state: what it holds open between two draws.
#[derive(Default)]
pub struct Local {
    /// Deletion was cancelled (from the link in the email, or Cancel deletion): the page says so above its first card
    /// until the person leaves it.
    pub deletion_cancelled: bool,
}

/// Whether something answers for `pane`: only then is a row a link or a button drawn.
fn answered(source: &dyn AccountSource, pane: Pane) -> bool {
    source.pane_state(pane) != PaneState::Unwired
}

fn header() -> Header<'static> {
    Header::new("Account").description("Your details, your plan and the apps that use this account.")
}

/// A plan's bar: what is used, as a share of the plan.
fn bar(share: f32, t: &Theme) -> El {
    let share = share.clamp(0.0, 1.0);
    let mut b = hrow()
        .key("plan-meter")
        .role("meter")
        .w_full()
        .h(6.0)
        .radius(3.0)
        .fill(t.separator);
    if share > 0.0 {
        b = b.child(el().key("plan-meter-used").grow(share).h(6.0).radius(3.0).fill(t.text));
    }
    if share < 1.0 {
        b = b.child(el().key("plan-meter-rest").grow(1.0 - share).h(6.0));
    }
    b
}

/// The plan card: the plan's facts on the page, the bar under them, and Manage on beebeeb.io at -16.
fn plan_card(plan: &Plan, share: Option<f32>, t: &Theme) -> El {
    let manage = button::button(
        button::keys("plan-manage"),
        "Manage on beebeeb.io",
        None,
        Variant::Secondary,
        button::Size::Md,
        ButtonState::Enabled,
        t,
    )
    .label("Manage on beebeeb.io, opens in the browser")
    .on_press(|s: &mut State| s.settings.ask(Intent::Web(plan::PLAN_PAGE)))
    // It opens the browser: the button ends with the external-link mark (A-account-1440).
    .child(kit::glyph("plan-manage-ext", &ic::EXTERNAL, 16.0, t.text));
    // The symbol is a small mark in the 40 grey tile, as Storage draws it.
    let tile = el()
        .key("summary-account-plan-symbol")
        .a11y_hidden()
        .size(40.0, 40.0)
        .center()
        .radius(crate::theme::scale::radius::PANEL)
        .fill(t.paper3)
        .child(kit::glyph("summary-account-plan-mark", &ic::DATABASE, 20.0, t.text));
    let card = summary_with_symbol(
        "summary-account-plan",
        Summary {
            symbol: &ic::DATABASE,
            title: plan.title.clone(),
            line: format!("{} {}", plan.used, plan.rest),
            button: Some(manage),
        },
        tile,
        t,
    );
    // The bar is always there, as the frame has it; a plan nobody read the share of shows the empty track.
    card.child(
        el().key("plan-meter-box")
            .w_full()
            .pt(12.0)
            .child(bar(share.unwrap_or(0.0), t)),
    )
}

fn details(source: &dyn AccountSource, t: &Theme) -> El {
    let who = source.identity();
    your_details(who.name, who.email, &|pane| answered(source, pane), t)
}

/// "Your details": Name, Sign-in email and Master key. A page nothing answers for leaves its row as the value alone:
/// never a row that leads to a page that is not there.
fn your_details(name: String, email: String, answers: &dyn Fn(Pane) -> bool, t: &Theme) -> El {
    let who_row =
        |key: &str, icon: &'static rune::Icon, title: &str, value: String, pane: Pane, frame: &'static str| {
            if answers(pane) {
                row(key, Row::new(icon, title, End::Arrow(Some(value))), t)
                    .on_press(move |s: &mut State| super::go(s, frame))
            } else {
                row(key, Row::new(icon, title, End::Value(value)), t)
            }
        };
    group(
        "group-account-details",
        Some("Your details"),
        vec![
            who_row("row-account-name", &ic::PEOPLE, "Name", name, Pane::Name, "DW-A64"),
            who_row(
                "row-account-email",
                &ic::MAIL,
                "Sign-in email",
                email,
                Pane::Email,
                "DW-A65",
            ),
            // The master key was shown once, at sign-up, and never again: this row only says so. No reveal, no
            // re-authentication, no regenerate.
            row(
                "row-account-master-key",
                Row::new(&ic::KEY, "Master key", End::Value("Shown once at sign-up".into())),
                t,
            ),
        ],
        Some("We can't show your master key again. Keep your 12 words on paper or in a password manager."),
        t,
    )
}

fn apps(products: &[(ProductKind, ProductState)], t: &Theme) -> El {
    let rows = products
        .iter()
        .map(|(kind, state)| {
            let icon: &'static rune::Icon = match kind {
                ProductKind::Drive => &ic::FOLDER,
                ProductKind::Pass => &ic::KEY,
                ProductKind::Vpn => &ic::GLOBE,
                ProductKind::Chat => &ic::CHAT,
                ProductKind::Mail => &ic::MAIL,
            };
            // The state is text, not only colour.
            row(
                &format!("row-account-app-{}", kind.label().to_lowercase()),
                Row::new(icon, kind.label(), End::Value(state.label().into())),
                t,
            )
        })
        .collect();
    group(
        "group-account-apps",
        Some(concat!("Beebeeb apps on ", beebeeb_engine::device_word!())),
        rows,
        Some("One account and one master key; each product keeps its own keys."),
        t,
    )
}

fn privacy(t: &Theme) -> El {
    let opens = |key: &str, icon: &'static rune::Icon, title: &str, page: &'static str| {
        row(
            key,
            Row::new(icon, title, End::External).description("Opens on beebeeb.io"),
            t,
        )
        .on_press(move |s: &mut State| s.settings.ask(Intent::Open(page)))
    };
    group(
        "group-account-privacy",
        Some("Privacy and data"),
        vec![
            opens("row-account-privacy", &ic::SHIELD, "Privacy", "privacy"),
            opens(
                "row-account-export",
                &ic::DOWNLOAD_TRAY,
                "Export my data",
                "export-my-data",
            ),
        ],
        None,
        t,
    )
}

/// Another Beebeeb app is signed in on this computer: only then is there anything for "all apps" to do.
fn another_app(products: &[(ProductKind, ProductState)]) -> bool {
    products
        .iter()
        .any(|(kind, state)| *kind != ProductKind::Drive && *state == ProductState::SignedIn)
}

/// A Mac deletes an app without asking it, so the sign-in stays behind. Windows asks when Beebeeb is uninstalled.
fn deleting_is_no_sign_out() -> Option<&'static str> {
    cfg!(target_os = "macos").then_some(concat!(
        "Deleting the app does not sign you out on ",
        beebeeb_engine::device_word!(),
        ". Sign out first if you give the Mac to someone else."
    ))
}

/// The last group: sign out of Drive, sign out of all apps (with another app signed in), and Delete.
fn leaving(source: &dyn AccountSource, products: &[(ProductKind, ProductState)], t: &Theme) -> Option<El> {
    let facts = source.security_facts();
    let mut rows = Vec::new();
    let button = |label: &str| End::Button {
        label: label.into(),
        asks: true,
    };
    if let Some(kept) = kept_keys::row_el(source, t) {
        rows.push(kept);
    }
    if facts.can_sign_out {
        rows.push(
            row(
                "row-account-sign-out",
                Row::new(&ic::SIGN_OUT, "Sign out of Drive", button("Sign out")).description(concat!(
                    "On ",
                    beebeeb_engine::device_word!(),
                    " only. The other Beebeeb apps stay signed in"
                )),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-A57")),
        );
    }
    if facts.can_sign_out_all && another_app(products) {
        rows.push(
            row(
                "row-account-sign-out-all",
                Row::new(&ic::SIGN_OUT, "Sign out of all Beebeeb apps", button("Sign out"))
                    .description(concat!("On ", beebeeb_engine::device_word!())),
                t,
            )
            .on_press(|s: &mut State| super::go(s, "DW-A57a")),
        );
    }
    if answered(source, Pane::Delete) {
        rows.push(
            row(
                "row-account-delete",
                Row::new(&ic::TRASH, "Delete your Beebeeb account", button("Delete"))
                    .description("After you confirm by email you can still undo it for a time")
                    .danger(),
                t,
            )
            .on_press(|s: &mut State| {
                // With a deletion pending the row keeps the way to Cancel (DW-A81) or Undo (DW-A82).
                let frame = match s.account.source.as_deref().map(|source| source.deletion()) {
                    Some(Deletion::LinkSent) => "DW-A81",
                    Some(Deletion::Scheduled { .. }) => "DW-A82",
                    _ => "DW-A58",
                };
                super::go(s, frame)
            }),
        );
    }
    let note = if facts.can_sign_out { deleting_is_no_sign_out() } else { None };
    (!rows.is_empty()).then(|| group("group-account-leaving", Some("Sign out and delete"), rows, note, t))
}

fn try_again(t: &Theme) -> El {
    button::button(
        button::keys("notice-account-retry"),
        "Try again",
        None,
        Variant::Secondary,
        button::Size::Md,
        ButtonState::Enabled,
        t,
    )
    .on_press(|s: &mut State| {
        if let Some(source) = s.account.source.as_mut() {
            source.reload(Pane::Account);
        }
    })
}

/// The sign-out confirm, when one is open.
fn sign_out_question(
    source: &dyn AccountSource,
    products: &[(ProductKind, ProductState)],
    dialog: Option<&Dialog>,
    signing: &SigningOut,
    unsaved_name: &str,
    t: &Theme,
) -> Option<El> {
    let apps_signed_in: Vec<&str> = products
        .iter()
        .filter(|(_, state)| *state != ProductState::NotSignedIn)
        .map(|(kind, _)| kind.label())
        .collect();
    sign_out::over_for(
        &source.security_facts(),
        &apps_signed_in,
        dialog,
        signing,
        unsaved_name,
        t,
    )
}

/// The page when the read failed, and the confirm over it: signing out stays there, so its question does too.
pub fn failed(
    source: &dyn AccountSource,
    dialog: Option<&Dialog>,
    signing: &SigningOut,
    unsaved_name: &str,
    t: &Theme,
) -> (El, Option<El>) {
    (
        state(source, PaneState::Failed, t),
        sign_out_question(source, &source.products(), dialog, signing, unsaved_name, t)
            .or_else(|| kept_keys::over(dialog, t)),
    )
}

/// The page, and the confirm over it when one is open. `signing`: where a sign-out asked from a confirm stands.
pub fn page(
    source: &dyn AccountSource,
    dialog: Option<&Dialog>,
    signing: &SigningOut,
    unsaved_name: &str,
    local: &Local,
    t: &Theme,
) -> (El, Option<El>) {
    let render = RENDER.with(Cell::get);
    // A scene's forced state (A-account-loading, -error, -ended) is the page's own state, as in [`pane`].
    if let Some(forced) = render.state {
        return (state(source, forced, t), None);
    }
    let products = source.products();
    let over = sign_out_question(source, &products, dialog, signing, unsaved_name, t)
        .or_else(|| kept_keys::over(dialog, t));
    let mut body = Vec::new();
    if source.offline() || render.offline {
        body.push(notice(
            "notice-account-offline",
            Notice {
                tone: NoticeTone::Grey,
                text: OFFLINE.into(),
                action: Some(try_again(t)),
            },
            t,
        ));
    }
    if source.frozen() {
        body.push(notice(
            "notice-account-frozen",
            Notice {
                tone: NoticeTone::Error,
                text: FROZEN.into(),
                action: None,
            },
            t,
        ));
    }
    if local.deletion_cancelled || render.cancelled {
        body.push(notice(
            "notice-account-cancelled",
            Notice {
                tone: NoticeTone::Done,
                text: CANCELLED.into(),
                action: None,
            },
            t,
        ));
    }
    if let Some(plan) = source.plan() {
        let share = source.plan_details().map(|d| d.share);
        body.push(plan_card(&plan, share, t));
    }
    body.push(details(source, t));
    body.push(apps(&products, t));
    body.push(privacy(t));
    body.extend(leaving(source, &products, t));
    (grid_page(header(), body, t), over)
}

/// The page's own shape while it loads: the plan card, then the details and the apps.
const SHAPE: [SkelGroup; 3] = [
    SkelGroup { title: false, rows: 1 },
    SkelGroup { title: false, rows: 3 },
    SkelGroup { title: false, rows: 5 },
];

/// The page while it is being read. With the sign-in address this computer knows, "Your details" stands at once
/// (nothing in it can be pressed yet) and only the plan is grey; without one the whole page is its grey shape.
pub(super) fn loading(email: Option<&str>, t: &Theme) -> El {
    let body = match email.filter(|email| !email.is_empty()) {
        None => vec![skeleton(&SHAPE, t)],
        Some(email) => vec![
            skeleton(&SHAPE[..1], t),
            your_details("\u{2026}".into(), email.into(), &|_| false, t),
        ],
    };
    grid_page(header(), body, t)
}

/// The page in a state that is not its content: asked and not answered ([`loading`]), the read failed (with Try
/// again; signing out and deleting stay), the session ended (Sign in), or nobody is signed in. Only while it loads is
/// anything of an account drawn: its sign-in address.
pub fn state(source: &dyn AccountSource, state: PaneState, t: &Theme) -> El {
    if state == PaneState::Loading {
        return loading(source.known_email().as_deref(), t);
    }
    let (symbol, title, line, button): (&'static rune::Icon, &str, &str, Option<El>) = match state {
        PaneState::SignedOut => (
            &ic::PADLOCK,
            "Not signed in",
            "Sign in and unlock Beebeeb to see your account.",
            None,
        ),
        PaneState::SessionEnded => (
            &ic::PADLOCK,
            "Your session ended",
            "Sign in again to see your account. Nothing was changed.",
            Some(
                button::button(
                    button::keys("summary-account-sign-in"),
                    "Sign in",
                    None,
                    Variant::Primary,
                    button::Size::Md,
                    ButtonState::Enabled,
                    t,
                )
                .on_press(|s: &mut State| super::go(s, "DW-A02")),
            ),
        ),
        // Not "nothing was changed": this state also follows a sign-out Beebeeb took, when the list could not be
        // read after it.
        _ => (
            &ic::WARN_CIRCLE,
            "Couldn't load this",
            "Beebeeb didn't answer.",
            Some(try_again(t)),
        ),
    };
    let mut body = vec![summary(
        "summary-account-state",
        Summary {
            symbol,
            title: title.into(),
            line: line.into(),
            button,
        },
        t,
    )];
    if state == PaneState::Failed {
        body.extend(leaving(source, &source.products(), t));
    }
    grid_page(header(), body, t)
}
