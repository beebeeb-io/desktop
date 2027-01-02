//! Recovery with the phrase, drawn: the email and the twelve words (DW-A47, DW-A48), the new
//! password (DW-A49) and "Password updated" (DW-A50). The files are not touched by any of it;
//! the copy says "recover" and "set a new password", never "reset".

use rune::{El, col, el, row};

use super::source::{NewPasswordProblem, PhraseProblem};
use super::steps::{CONFIRM_KEY, Pictured};
use super::view::{GENERIC_FAILURE, UNREACHABLE_RECOVER, UNREACHABLE_TITLE, actions};
use super::view_steps::{escape_first, open, primary, then, word_grid};
use super::{EMAIL_KEY, PASSWORD_KEY, Ui, act, icons};
use crate::State;
use crate::theme::scale::space;
use crate::theme::tokens::{Theme, type_};
use crate::ui::au::{self, ButtonKind, ButtonSize, ButtonState, FieldSpec, FieldState, Keys, Tone};
use crate::ui::au_entry::{self, FocusedSpec};
use crate::ui::kit;

/// What the new password's step says for each of its answers (DW-A49 draws none: these are the rule's words). Past
/// the registration the window cannot tell whether the password changed, so those words are true either way.
const TOO_SHORT: &str = "Too short for your account. Nothing was changed: choose a longer password.";
const BREACHED: &str = "This password appears in known data breaches. Nothing was changed: choose a different one.";
// The engine's `Offline` is also a breach check that could not be made: words true for both.
const SET_OFFLINE: &str = "Beebeeb couldn't be reached, or couldn't check this password against known breaches. Try \
     again. If your new password was already set, sign in with it.";
const SET_RATE_LIMITED: &str = "Too many tries. Wait a moment, then try again.";
const SET_ENDED: &str =
    "If your new password was set, sign in with it. If not, go back and enter your master key again.";
const SET_OTHER: &str =
    "That didn't finish, and nothing was signed in. Try again. If your new password was already set, sign in with it.";

/// The banner when the phrase did not verify. DW-A48 draws the wrong phrase; the hourly limit's
/// words are the board's rule for it.
fn problem_banner(k: &mut Keys, problem: &PhraseProblem, t: &Theme) -> El {
    match problem {
        PhraseProblem::WrongPhrase { .. } => au::banner(
            k,
            Tone::Red,
            &icons::INFO,
            Some("That master key doesn't open this account"),
            Some("Check the words against what you wrote down. Nothing was changed, and your password is as it was."),
            true,
            t,
        ),
        PhraseProblem::TooManyTries => au::banner(
            k,
            Tone::Red,
            &icons::INFO,
            None,
            Some("Too many attempts. For security, wait an hour and try again."),
            true,
            t,
        ),
        PhraseProblem::Offline => au::banner(
            k,
            Tone::Neutral,
            &icons::OFFLINE,
            Some("You're offline"),
            Some("Connect to sign in. Nothing was sent."),
            true,
            t,
        ),
        PhraseProblem::Unreachable => au::banner(
            k,
            Tone::Neutral,
            &icons::OFFLINE,
            Some(UNREACHABLE_TITLE),
            Some(UNREACHABLE_RECOVER),
            true,
            t,
        ),
        PhraseProblem::Other => au::banner(k, Tone::Red, &icons::INFO, None, Some(GENERIC_FAILURE), true, t),
    }
}

pub fn recover(ui: &Ui, k: &mut Keys, t: &Theme) -> El {
    let mut c = au::column()
        .child(au::back_link("Recovery options", &icons::BACK, t).on_press_tx(act(Ui::leave_recovery)))
        .child(au::heading(
            "Enter your master key (12 words)",
            Some("Enter your email and your master key (12 words)."),
            false,
            t,
        ));
    if let Some(problem) = ui.phrase_problem() {
        c = c.child(problem_banner(k, problem, t));
    }
    c = c
        .child(au::field(
            k,
            FieldSpec {
                label: "Email",
                icon: Some(&icons::MAIL),
                state: FieldState::Rest,
                message: None,
                mono: false,
            },
            &ui.email,
            EMAIL_KEY,
            |s: &mut State| &mut open(s).email,
            None,
            t,
        ))
        .child(word_grid(ui, t));
    let state = if ui.recovering() {
        ButtonState::Busy
    } else if ui.can_verify_phrase() {
        ButtonState::Enabled
    } else {
        ButtonState::Disabled
    };
    let mut foot = actions(6.0).child(primary(
        k,
        "Verify master key",
        Some(&icons::KEY),
        state,
        Ui::verify_phrase,
        t,
    ));
    // The way to the honest dead end is offered once a phrase did not verify (DW-A48).
    if ui.phrase_problem().is_some() {
        foot = foot.child(
            au::button(
                k,
                "I don't have it",
                None,
                ButtonKind::Ghost,
                ButtonSize::Md,
                ButtonState::Enabled,
                t,
            )
            .on_press_tx(act(|ui| ui.cannot_recover(true))),
        );
    }
    c.child(foot)
}

/// The strength meter under the new password (`.kit-strength`): four bars and the engine's
/// words. One lit bar is red, two are grey, three and four are green.
fn strength(key: &str, ui: &Ui, t: &Theme) -> El {
    let verdict = ui.strength();
    let lit = verdict.as_ref().map_or(0, |v| usize::from(v.bars.min(4)));
    let ink = match lit {
        1 => t.red,
        2 => t.text_tertiary,
        _ => t.green,
    };
    let mut bars = row().grow(1.0).gap(space::S4).center_y();
    for i in 0..4 {
        bars = bars.child(
            el().key(format!("{key}-strength-{i}"))
                .grow(1.0)
                .h(4.0)
                .radius(2.0)
                .fill(if i < lit { ink } else { t.separator }),
        );
    }
    let mut meter = row()
        .key(format!("{key}-meter"))
        .role("status")
        .h(17.0)
        .mx(2.0)
        .gap(space::S10)
        .center_y()
        .child(bars);
    if let Some(verdict) = verdict {
        meter = meter
            .label(format!("Password strength: {}", verdict.words))
            .child(kit::label(format!("{key}-strength"), verdict.words, type_::STATUS, t.text_tertiary).a11y_hidden());
    }
    meter
}

/// The words under the new password, for a problem with the password itself.
fn password_words(problem: NewPasswordProblem) -> Option<&'static str> {
    match problem {
        NewPasswordProblem::TooShort => Some(TOO_SHORT),
        NewPasswordProblem::Breached => Some(BREACHED),
        NewPasswordProblem::Offline
        | NewPasswordProblem::RateLimited { .. }
        | NewPasswordProblem::Ended
        | NewPasswordProblem::SignInRequired
        | NewPasswordProblem::Other => None,
    }
}

/// The banner above the fields, for a problem that is not the password's (as recovery's first step draws its own).
/// `SignInRequired` is never drawn here: the window shows the password updated instead (`Screen::PasswordChanged`).
fn set_banner(k: &mut Keys, problem: NewPasswordProblem, t: &Theme) -> Option<El> {
    let (tone, icon, title, words) = match problem {
        NewPasswordProblem::TooShort | NewPasswordProblem::Breached | NewPasswordProblem::SignInRequired => {
            return None;
        }
        NewPasswordProblem::Offline => (Tone::Neutral, &icons::INFO, None, SET_OFFLINE),
        NewPasswordProblem::RateLimited { .. } => (Tone::Red, &icons::INFO, None, SET_RATE_LIMITED),
        NewPasswordProblem::Ended => (Tone::Red, &icons::INFO, Some("This recovery has ended"), SET_ENDED),
        NewPasswordProblem::Other => (Tone::Red, &icons::INFO, None, SET_OTHER),
    };
    Some(au::banner(k, tone, icon, title, Some(words), true, t))
}

pub fn new_password(ui: &Ui, k: &mut Keys, t: &Theme) -> El {
    // The board gives this step no error of its own: each answer's words (`password_words`, `set_banner`).
    let problem = ui.set_problem();
    let message = problem.and_then(password_words);
    let banner = problem.and_then(|problem| set_banner(k, problem, t));
    let eye = au::field_action(
        "field-0",
        if ui.password.is_revealed() {
            "Hide password"
        } else {
            "Show password"
        },
        &icons::EYE,
        t,
    )
    .on_press_tx(act(Ui::toggle_password));
    let new = au_entry::focused_field(
        k,
        FocusedSpec {
            label: "New password",
            icon: Some(&icons::LOCK),
            error: message,
            mono: false,
            pictured: ui.pictured() == Some(Pictured::NewPassword),
        },
        &ui.password,
        PASSWORD_KEY,
        |s: &mut State| &mut open(s).password,
        then(|ui| ui.pictured = None),
        escape_first,
        Some(eye),
        t,
    )
    .child(strength("field-0", ui, t));
    let confirm = au::field(
        k,
        FieldSpec {
            label: "Confirm password",
            icon: Some(&icons::LOCK),
            state: FieldState::Rest,
            message: None,
            mono: false,
        },
        &ui.confirm,
        CONFIRM_KEY,
        |s: &mut State| &mut open(s).confirm,
        None,
        t,
    );
    let state = if ui.setting() {
        ButtonState::Busy
    } else if ui.can_set_password() {
        ButtonState::Enabled
    } else {
        ButtonState::Disabled
    };
    let mut c = au::column()
        .child(au::back_link("Back", &icons::BACK, t).on_press_tx(act(Ui::recover_with_phrase)))
        .child(au::heading(
            "Set a new password",
            Some("Your master key was verified. Choose a strong password for your account."),
            false,
            t,
        ));
    if let Some(banner) = banner {
        c = c.child(banner);
    }
    let mut foot = actions(6.0).child(primary(k, "Set new password", None, state, Ui::set_password, t));
    // An ended recovery sets nothing (the button is off): the way on is to sign in, or Back to the words.
    if problem == Some(NewPasswordProblem::Ended) {
        foot = foot.child(
            au::button(
                k,
                "Sign in",
                None,
                ButtonKind::Ghost,
                ButtonSize::Md,
                ButtonState::Enabled,
                t,
            )
            .on_press_tx(act(Ui::sign_in_with_new_password)),
        );
    }
    c.child(col().w_full().gap(11.0).child(new).child(confirm)).child(foot)
}

/// The new password was set and the account asks for a normal sign-in with it (two-factor, or an older server): DW-A50's
/// layout with the words that are true here. Nothing was unlocked, so the button signs in, not "Continue to Drive". No
/// board frame (`FRAMES.md`, flagged deviations).
pub fn password_changed(k: &mut Keys, t: &Theme) -> El {
    au::column()
        .child(au::hero_tile(&icons::CHECK, Tone::Green, 0.0, t))
        .child(au::heading(
            "Password updated",
            Some("Your password was changed. Sign in with your new password to open your vault. Your files are unchanged."),
            true,
            t,
        ))
        .child(
            actions(6.0).child(
                au::button(
                    k,
                    "Sign in",
                    None,
                    ButtonKind::Primary,
                    ButtonSize::Lg,
                    ButtonState::Enabled,
                    t,
                )
                .on_press_tx(act(Ui::sign_in_with_new_password))
                .default_button(),
            ),
        )
}

pub fn password_updated(k: &mut Keys, t: &Theme) -> El {
    au::column()
        .child(au::hero_tile(&icons::CHECK, Tone::Green, 0.0, t))
        .child(au::heading(
            "Password updated",
            Some("Your vault is unlocked with your new password. Your files are unchanged. Other devices were signed out."),
            true,
            t,
        ))
        .child(
            actions(6.0).child(
                au::button(
                    k,
                    "Continue to Drive",
                    None,
                    ButtonKind::Primary,
                    ButtonSize::Lg,
                    ButtonState::Enabled,
                    t,
                )
                .on_press_tx(act(Ui::continue_to_drive))
                .default_button(),
            ),
        )
}
