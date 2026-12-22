//! Security, ONE page on the settings kit of variant A (`design/desktop-settings-2026-12/A-security-*`): the summary
//! card ("7 of 7 security steps done"), what is left to do, then Sign-in, This Mac / This PC and Devices, each row ending
//! with exactly one thing (an arrow, a switch, a menu, a button) at -16 (-32 for a value before an arrow). Every row
//! that opens a page is ONE control; the sub-pages are the other set-0x tasks'.
//!
//! **Honest states.** Everything drawn comes from [`SecurityFacts`], where each part is known or not. A part nobody read
//! says "Not known" (or "Offline" when Beebeeb cannot be reached); a part the source is reading says "Loading"; with
//! nothing known and a read out, the page is its own shape in grey (`skeleton`). No score and no mark is ever drawn
//! from a value that was not read. A row whose page nothing answers for is not drawn: a row either works or is not there.
//!
//! The sign-out confirms and the Delete flow left this page (set-03 puts their rows on Account): the confirms live in
//! `sign_out.rs` and still open by their frame ids. App lock's delay menu is DW-0716 (`app_lock.rs`).

use std::cell::Cell;

use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::account_set as set;
use crate::ui::button::{self, ButtonState, Variant};
use crate::ui::kit;
use crate::ui::settings_grid::{
    group, notice, page, row, skeleton, summary, summary_with_symbol, End, Header, Notice, NoticeTone, Row, SkelGroup,
    Summary,
};
use crate::State;
use rune::{el, El};

use super::source::{score, AccountSource, Count, EventKind, Factor, FactorKind, PaneState, SecurityFacts};
use super::{icons, sign_out, Dialog};

pub use super::sign_out::{arrive, SigningOut};
pub(super) use super::sign_out::{follow_save, settle_sign_out};

/// What a part says when nobody read it.
pub(super) const NOT_KNOWN: &str = "Not known";
/// What a part says while Beebeeb is being asked for it ([`SecurityFacts::reading`], [`Count::Reading`]).
pub(super) const LOADING: &str = "Loading";
/// What a part read from Beebeeb says when Beebeeb could not be reached to read it.
pub(super) const OFFLINE: &str = "Offline";

thread_local! {
    /// Renders only (`scenes/security_overview.rs`, A-security-offline): draw the page as for a source that cannot
    /// reach Beebeeb. Per thread, so a test that sets it cannot change another's page.
    static RENDER_OFFLINE: Cell<bool> = const { Cell::new(false) };
}

/// A scene's switch for [`RENDER_OFFLINE`].
pub(super) fn render_as_offline(on: bool) {
    RENDER_OFFLINE.with(|c| c.set(on));
}

fn offline(source: &dyn AccountSource) -> bool {
    source.offline() || RENDER_OFFLINE.with(Cell::get)
}

/// The words for a part read from Beebeeb that nobody read: offline, or not known.
fn unread(source: &dyn AccountSource) -> &'static str {
    if offline(source) {
        OFFLINE
    } else {
        NOT_KNOWN
    }
}

fn factor_icon(kind: FactorKind) -> &'static rune::Icon {
    match kind {
        FactorKind::EmailVerified => &icons::MAIL,
        FactorKind::TwoFactor => &icons::SHIELD,
        FactorKind::StrongPassword => &icons::KEY,
        FactorKind::RecoveryPhraseSaved => &icons::KEY,
        FactorKind::Passkeys => &icons::PASSKEY,
        FactorKind::PasswordNotInBreach => &icons::EYE_OFF,
        FactorKind::Sessions => &ic::LAPTOP,
    }
}

fn factor_slug(kind: FactorKind) -> &'static str {
    match kind {
        FactorKind::EmailVerified => "email",
        FactorKind::TwoFactor => "two-factor",
        FactorKind::StrongPassword => "password",
        FactorKind::RecoveryPhraseSaved => "master-key",
        FactorKind::Passkeys => "passkeys",
        FactorKind::PasswordNotInBreach => "breach",
        FactorKind::Sessions => "devices",
    }
}

/// Why a factor that is left to do matters, in one line (no full stop: a row's description has none).
fn why(kind: FactorKind) -> &'static str {
    match kind {
        FactorKind::EmailVerified => "Shows the address is yours, so sign-in mail reaches you",
        FactorKind::TwoFactor => "A code from your phone at sign-in, so a stolen password is not enough",
        FactorKind::StrongPassword => "A longer password is harder to guess",
        FactorKind::RecoveryPhraseSaved => "Your master key (12 words) gets you back in when you forget your password",
        FactorKind::Passkeys => concat!(
            "Sign in with ",
            beebeeb_engine::unlock_name!(),
            " or your phone instead of typing your password"
        ),
        FactorKind::PasswordNotInBreach => "This password is in a known leak. Change it",
        FactorKind::Sessions => "See which devices are signed in, and end the ones you don't use",
    }
}

/// Whether something answers for the page `frame` shows: only then is a row a link or a button drawn.
fn answered(source: &dyn AccountSource, frame: &str) -> bool {
    super::local(frame).is_none_or(|(pane, _)| source.pane_state(pane) != PaneState::Unwired)
}

/// A row that opens `frame`. While nothing answers for that page the row is not drawn.
fn leads(key: &str, r: Row, frame: &'static str, source: &dyn AccountSource, t: &Theme) -> Option<El> {
    answered(source, frame).then(|| row(key, r, t).on_press(move |s: &mut State| super::go(s, frame)))
}

/// A group of the rows that are drawn; none drawn, no group.
fn group_of(key: &str, title: &str, rows: Vec<Option<El>>, t: &Theme) -> Option<El> {
    let rows: Vec<El> = rows.into_iter().flatten().collect();
    (!rows.is_empty()).then(|| group(key, Some(title), rows, None, t))
}

/// The factors, when there is a score to say: known and not empty.
fn scored(facts: &SecurityFacts) -> Option<&[Factor]> {
    facts.factors.as_deref().filter(|factors| !factors.is_empty())
}

/// Nothing at all is known and the source is reading: the page is its own shape in grey.
fn loading(facts: &SecurityFacts) -> bool {
    facts.reading
        && scored(facts).is_none()
        && facts.password_changed.is_none()
        && facts.two_factor.is_none()
        && facts.passkeys.is_none()
        && facts.activity.is_none()
        && !matches!(facts.sessions, Count::Known(_))
}

/// The page's own shape while it loads: the summary card, then three groups of three rows.
const SHAPE: [SkelGroup; 4] = [
    SkelGroup { title: false, rows: 1 },
    SkelGroup { title: false, rows: 3 },
    SkelGroup { title: false, rows: 3 },
    SkelGroup { title: false, rows: 3 },
];

/// The summary card. With no factors: no count, no "Nothing to do", and a sentence that says there is no score.
fn score_card(facts: &SecurityFacts, source: &dyn AccountSource, t: &Theme) -> El {
    let Some(factors) = scored(facts) else {
        let (title, line) = if facts.reading {
            ("Loading your security score", "Asking Beebeeb which steps are done")
        } else {
            (
                "Security score not known yet",
                "Beebeeb can't say yet which steps are done. Nothing on this page is a guess.",
            )
        };
        return summary(
            "summary-security",
            Summary {
                symbol: &ic::SHIELD,
                title: title.into(),
                line: line.into(),
                button: None,
            },
            t,
        );
    };
    // The score counts the design's seven steps. Beebeeb's score read carries only some of them; the rest (password,
    // recovery phrase, breach check, devices) are set at sign-up and cannot be undone here, so a signed-in account
    // has them done.
    let all = seven_steps(factors);
    let (ok, of) = score(&all);
    // The line adds up with the title: every step not done is left (n of N done, N - n left). A step with no row on
    // this computer (a passkey on a Mac) is still left; the line says so, and the To do group does not list it.
    let left = of - ok;
    let here = factors.iter().filter(|f| can_fix(f, source)).count();
    let mut says = match left {
        0 => "Nothing to do.".to_string(),
        1 => "One thing left to do.".to_string(),
        n => format!("{} things left to do.", count_in_words(n)),
    };
    match left.saturating_sub(here) {
        0 => {}
        1 => says.push_str(" One can't be done in this app."),
        n => says.push_str(&format!(" {} can't be done in this app.", count_in_words(n))),
    }
    // A progress ring of the steps done, with a check inside when all are, a small shield while some are left.
    let ring = el()
        .key("summary-security-symbol")
        .a11y_hidden()
        .size(40.0, 40.0)
        .center()
        .child(set::ring("summary-security-ring", 40.0, 3.0, ok as f32 / of as f32, t.text, t).absolute(0.0, 0.0))
        .child(kit::glyph(
            "summary-security-mark",
            if ok == of { &ic::CHECK } else { &ic::SHIELD },
            18.0,
            t.text,
        ));
    summary_with_symbol(
        "summary-security",
        Summary {
            symbol: &ic::SHIELD,
            title: format!("{ok} of {of} security steps done"),
            line: says,
            button: None,
        },
        ring,
        t,
    )
}

/// The score's steps as the frame counts them ("N of 7"): what Beebeeb said, then each of the seven it did not say, done.
fn seven_steps(said: &[Factor]) -> Vec<Factor> {
    const ALL: [(FactorKind, &str); 7] = [
        (FactorKind::EmailVerified, "Email verified"),
        (FactorKind::TwoFactor, "Authenticator app"),
        (FactorKind::StrongPassword, "Strong when it was set"),
        (FactorKind::RecoveryPhraseSaved, "Confirmed at sign-up"),
        (FactorKind::Passkeys, "Passkey added"),
        (FactorKind::PasswordNotInBreach, "Checked when it was set"),
        (FactorKind::Sessions, "Every device is recognized"),
    ];
    let mut steps = said.to_vec();
    for (kind, says) in ALL {
        if !steps.iter().any(|f| f.kind == kind) {
            steps.push(Factor {
                kind,
                done: true,
                says: says.to_string(),
            });
        }
    }
    steps
}

/// A number in words up to ten, digits above.
fn count_in_words(n: usize) -> String {
    const WORDS: [&str; 11] = [
        "Zero", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten",
    ];
    WORDS.get(n).map_or_else(|| n.to_string(), |w| (*w).to_string())
}

/// Whether a step that is not done has a row and a button here: what answers for its page, and a passkey only where
/// one can be added.
fn can_fix(f: &Factor, source: &dyn AccountSource) -> bool {
    !f.done && answered(source, f.kind.fix_frame()) && (f.kind != FactorKind::Passkeys || source.can_add_passkey())
}

/// What is left to do, each with the button that fixes it (the first is the page's one amber button).
fn to_do(facts: &SecurityFacts, source: &dyn AccountSource, t: &Theme) -> Option<El> {
    let rows: Vec<Option<El>> = scored(facts)?
        .iter()
        .filter(|f| can_fix(f, source))
        .enumerate()
        .map(|(i, f)| {
            let frame = f.kind.fix_frame();
            let key = format!("row-security-todo-{}", factor_slug(f.kind));
            // Only what can be done here is listed (the filter above): a step with no action, a passkey on a Mac, is
            // not a to-do row, and the score line does not count it.
            let variant = if i == 0 { Variant::Primary } else { Variant::Secondary };
            let end = End::Code(
                button::button(
                    button::keys(&format!("{key}-btn")),
                    f.kind.fix_label(),
                    None,
                    variant,
                    button::Size::Md,
                    ButtonState::Enabled,
                    t,
                )
                .label(format!("{}, {}", f.kind.fix_label(), f.says))
                .on_press(move |s: &mut State| super::go(s, frame)),
            );
            Some(row(
                &key,
                Row::new(factor_icon(f.kind), f.kind.title(), end).description(why(f.kind)),
                t,
            ))
        })
        .collect();
    group_of("group-security-todo", "To do", rows, t)
}

fn sign_in(facts: &SecurityFacts, source: &dyn AccountSource, t: &Theme) -> Option<El> {
    // Password: "Changed on 14 Dec 2026"; nothing read says so in the value, never a made-up day.
    let (password_desc, password_value) = match &facts.password_changed {
        Some(when) => (Some(format!("Changed {when}")), None),
        None if facts.reading => (None, Some(LOADING)),
        None if offline(source) => (None, Some(OFFLINE)),
        // Beebeeb gives no day for a password set before it recorded days: that is "not known", and true.
        None => (Some("Last change not known".to_string()), None),
    };
    let password = Row::new(&icons::KEY, "Password", End::Arrow(password_value.map(str::to_string)));
    let password = match password_desc {
        Some(d) => password.description(d),
        None => password,
    };
    let (two_value, two_desc): (String, Option<String>) = match (facts.two_factor, facts.backup_codes) {
        (Some(true), Some((left, of))) => ("On".into(), Some(format!("{left} of {of} backup codes left"))),
        (Some(true), None) => ("On".into(), None),
        (Some(false), _) => ("Off".into(), Some("Your password alone signs you in".into())),
        (None, _) if facts.reading => (LOADING.into(), None),
        (None, _) => (unread(source).into(), None),
    };
    let two = Row::new(&icons::SHIELD, "Two-factor authentication", End::Arrow(Some(two_value)));
    let two = match two_desc {
        Some(d) => two.description(d),
        None => two,
    };
    let (passkeys_value, passkeys_desc) = match facts.passkeys {
        Some(0) => ("None".to_string(), Some("An extra way to confirm it's you")),
        Some(n) => (n.to_string(), Some("An extra way to confirm it's you")),
        None if facts.reading => (LOADING.to_string(), None),
        None => (unread(source).to_string(), None),
    };
    let passkeys = Row::new(&icons::PASSKEY, "Passkeys", End::Arrow(Some(passkeys_value)));
    let passkeys = match passkeys_desc {
        Some(d) => passkeys.description(d),
        None => passkeys,
    };
    group_of(
        "group-security-sign-in",
        "Sign-in",
        vec![
            leads("row-security-password", password, "DW-A67", source, t),
            leads("row-security-two-factor", two, "DW-A71", source, t),
            leads("row-security-passkeys", passkeys, "DW-A73", source, t),
        ],
        t,
    )
}

/// What opens Beebeeb, said as it is on this computer: Touch ID or Windows Hello where there is one, the account
/// password where there is not.
fn opens_with() -> String {
    let how = crate::shell::biometrics::unlock_how();
    if crate::shell::biometrics::available() {
        format!("Opens with {how}")
    } else {
        "Opens with your account password".to_string()
    }
}

/// App lock is Drive's own row (the board's `securityExtra` slot, DW-0716): its switch is here, not on a page behind
/// it. A source that gives no app lock (nothing acts on it in this build) draws no row.
fn lock_rows(facts: &SecurityFacts, t: &Theme) -> Vec<Option<El>> {
    let Some((on, after)) = facts.app_lock.as_ref() else {
        return vec![None, None, None];
    };
    let on = *on;
    let lock = row(
        "row-security-lock",
        Row::new(&ic::PADLOCK, "Lock Beebeeb", End::Switch { on, enabled: true }).description(if on {
            opens_with()
        } else {
            concat!(
                "Off: anyone using ",
                beebeeb_engine::device_word!(),
                " can open Beebeeb"
            )
            .to_string()
        }),
        t,
    )
    .on_press(move |s: &mut State| {
        if let Some(source) = s.account.source.as_mut() {
            source.set_app_lock(!on);
        }
    });
    // Windows Hello did not confirm turning it off or a longer delay: the account password can (D-2).
    let password = facts
        .app_lock_password
        .as_ref()
        .map(|offer| super::app_lock_password::row(offer.not_set_up, t));
    // A source that gives no delay (nothing acts on it in this version) gets no delay control.
    let delay = (on && !after.is_empty()).then(|| {
        row(
            "row-security-lock-after",
            Row::new(
                &icons::CLOCK,
                "Lock again after",
                End::Menu {
                    choice: after.clone(),
                    menu_at: super::app_lock::ANCHOR.into(),
                },
            )
            .description(concat!("When you're away from ", beebeeb_engine::device_word!())),
            t,
        )
        .on_press(|s: &mut State| super::go(s, "DW-0716"))
    });
    vec![Some(lock), password, delay]
}

/// "Hide Beebeeb from screen capture": a per-PC switch, off by default (`shell::capture_setting`).
fn capture_row(on: bool, t: &Theme) -> El {
    row(
        "row-security-capture",
        Row::new(
            &icons::EYE_OFF,
            "Hide Beebeeb from screen capture",
            End::Switch { on, enabled: true },
        )
        .description(if on {
            "Screenshots, recordings and remote desktop show nothing of Beebeeb"
        } else {
            "Also hides it from screen shares and remote desktop"
        }),
        t,
    )
    .on_press(move |s: &mut State| s.shell.set_hide_from_capture(!on))
}

fn this_device(facts: &SecurityFacts, hide_capture: bool, t: &Theme) -> Option<El> {
    let mut rows = lock_rows(facts, t);
    rows.push(Some(capture_row(hide_capture, t)));
    group_of(
        "group-security-this-device",
        beebeeb_engine::device_word_cap!(),
        rows,
        t,
    )
}

/// The last sign-in, in the words after "Last sign-in": the first event that is a sign-in, when it was.
fn last_sign_in(facts: &SecurityFacts) -> Option<String> {
    let events = facts.activity.as_ref()?.as_ref()?;
    let e = events.iter().find(|e| e.kind == EventKind::SignIn)?;
    Some(
        e.when_where
            .split(" \u{b7} ")
            .next()
            .unwrap_or(&e.when_where)
            .to_string(),
    )
}

fn devices(facts: &SecurityFacts, source: &dyn AccountSource, t: &Theme) -> Option<El> {
    // "N signed in": true of devices and of sessions alike (a source lists one or the other).
    let signed_in = match facts.sessions {
        Count::Known(n) => format!("{n} signed in"),
        Count::Reading => LOADING.into(),
        Count::NotKnown => unread(source).into(),
    };
    let sessions = Row::new(&ic::LAPTOP, "Devices and sessions", End::Arrow(Some(signed_in)))
        .description("Where your account is signed in");
    let approve =
        Row::new(&crate::theme::icons::PLUS, "Sign in a new device", End::Arrow(None)).description("Type the code it shows");
    let (value, desc) = match &facts.activity {
        // Not read: the way to the page stays, when the page answers.
        None => (
            Some(unread(source).to_string()),
            "Sign-ins and security changes".to_string(),
        ),
        Some(None) => (None, "Security logging is off: nothing is recorded".to_string()),
        Some(Some(events)) if events.is_empty() => (None, "Recording is on. Nothing recorded yet".to_string()),
        Some(Some(_)) => (
            None,
            match last_sign_in(facts) {
                Some(when) => format!("Last sign-in {when}"),
                None => "Sign-ins and security changes".to_string(),
            },
        ),
    };
    let activity = Row::new(&icons::ACTIVITY, "Sign-in activity", End::Arrow(value)).description(desc);
    group_of(
        "group-security-devices",
        "Devices",
        vec![
            leads("row-security-devices", sessions, "DW-A55", source, t),
            leads("row-security-approve", approve, "DW-A12", source, t),
            leads("row-security-activity", activity, "DW-A77", source, t),
        ],
        t,
    )
}

/// The grey notice above the first card while Beebeeb cannot be reached: the page stays readable.
fn offline_notice(t: &Theme) -> El {
    let retry = button::button(
        button::keys("notice-security-offline-retry"),
        "Try again",
        None,
        Variant::Secondary,
        button::Size::Md,
        ButtonState::Enabled,
        t,
    )
    .on_press(|s: &mut State| {
        if let Some(source) = s.account.source.as_mut() {
            source.reload(super::Pane::Security);
        }
    });
    notice(
        "notice-security-offline",
        Notice {
            tone: NoticeTone::Grey,
            text: "Can't reach Beebeeb. What's shown here may be out of date.".into(),
            action: Some(retry),
        },
        t,
    )
}

/// The page, and the confirm or the menu over it when one is open. `signing`: where a sign-out asked from a confirm
/// stands.
pub fn pane(
    source: &dyn AccountSource,
    dialog: Option<&Dialog>,
    signing: &SigningOut,
    unsaved_name: &str,
    hide_capture: bool,
    t: &Theme,
) -> (El, Option<El>) {
    let facts = source.security_facts();
    let over = sign_out::over(&facts, dialog, signing, unsaved_name, t).or_else(|| match dialog {
        Some(Dialog::LockDelay(hot)) => match &facts.app_lock {
            Some((true, after)) if !after.is_empty() => Some(super::app_lock::menu(after, *hot, t)),
            _ => None,
        },
        _ => None,
    });
    let header = Header::new("Security").description(concat!(
        "How you sign in, and what protects Beebeeb on ",
        beebeeb_engine::device_word!(),
        "."
    ));
    let body = if loading(&facts) {
        vec![skeleton(&SHAPE, t)]
    } else {
        let mut body = Vec::new();
        if offline(source) {
            body.push(offline_notice(t));
        }
        body.push(score_card(&facts, source, t));
        body.extend(
            [
                to_do(&facts, source, t),
                sign_in(&facts, source, t),
                this_device(&facts, hide_capture, t),
                devices(&facts, source, t),
            ]
            .into_iter()
            .flatten(),
        );
        body
    };
    (page(header, body, t), over)
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;
