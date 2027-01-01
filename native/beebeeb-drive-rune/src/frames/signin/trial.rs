//! The free trial on the screen of an account without a plan (DW-0014): the words and the two buttons that change
//! when the account may start one, and the sentence that says why there is none, or why it did not start.
//!
//! What is offered, whether a start runs and how it ended are the source's ([`Trial`]); nothing here asks or waits.

use super::{ask_source, button_in, open_page, sign_out};
use crate::frames::global::source::size_words;
use crate::frames::signin::source::{Trial, TrialOffer, TrialStart};
use crate::theme::icons_settings as ic;
use crate::theme::scale::{self, space};
use crate::theme::tokens::{self, Theme};
use crate::ui::button::{ButtonState, Size, Variant};
use crate::ui::kit;
use crate::State;
use rune::{col, Align, El};

/// What the server keeps the files of an account that never paid for after its trial ended. The offer does not carry
/// it: this is the server's number for such an account.
const KEPT_DAYS: u32 = 14;

const START_TRIAL: &str = "start-trial";
pub(super) const START_KEY: &str = "gate-trial";
pub(super) const PLANS_KEY: &str = "gate-plans";

/// The title and the text of the offer; `None`: no trial is offered, the screen says what it says without one.
pub(super) fn offered(trial: Trial) -> Option<(String, String)> {
    let Some(TrialOffer::Offered { days, cap_bytes }) = trial.offer else {
        return None;
    };
    Some((
        "Start with a free trial".into(),
        format!(
            "Your account is ready. Try Beebeeb for {days} days with up to {}. No card, nothing to cancel.",
            size_words(cap_bytes)
        ),
    ))
}

/// What stands between the text and the buttons.
pub(super) fn said(trial: Trial, t: &Theme) -> Vec<El> {
    let line = |key: &str, words: &str, style, color| {
        kit::label(key, words, style, color)
            .wrap()
            .align(Align::Center)
            .w_full()
    };
    match trial.offer {
        Some(TrialOffer::Offered { .. }) => {
            let after = format!(
                "If you do not choose a plan by then, your files become read-only and are deleted {KEPT_DAYS} days \
                 after it ends."
            );
            let mut lines = vec![line("trial-after", &after, tokens::type_::CAPTION, t.text_tertiary)];
            if let Some(refused) = trial.refused.and_then(refusal) {
                lines.push(
                    line("trial-refused", refused, scale::text::SUB, tokens::red_text(t.dark))
                        .mt(4.0)
                        .role("alert")
                        .live_region(rune::LiveRegion::Assertive),
                );
            }
            lines
        }
        Some(TrialOffer::UsedBefore) => vec![why_not(
            line(
                "trial-why",
                "This email inbox has already had a free trial, so this account starts without one. You can pick a \
                 plan now.",
                scale::text::SUB,
                t.text_tertiary,
            ),
        )],
        Some(TrialOffer::NotNow) => vec![why_not(line(
            "trial-why",
            "We are not starting new trials right now. You can still subscribe to a plan.",
            scale::text::SUB,
            t.text_tertiary,
        ))],
        Some(TrialOffer::Unknown) | None => Vec::new(),
    }
}

/// Why there is no trial: no error, and said when it comes.
fn why_not(line: El) -> El {
    line.mt(4.0).role("status").live_region(rune::LiveRegion::Polite)
}

/// The sentence of a start that was refused. The other endings change what is offered or open the files.
fn refusal(answer: TrialStart) -> Option<&'static str> {
    match answer {
        TrialStart::ConfirmEmail => Some("Confirm your email address first, then start the trial."),
        TrialStart::TooMany => Some("Too many trials were started from your network today. Try again later."),
        TrialStart::NoAnswer | TrialStart::Failed => {
            Some("We could not start the trial. Nothing was charged and your files are unchanged.")
        }
        TrialStart::Started | TrialStart::UsedBefore | TrialStart::NotNow => None,
    }
}

/// The buttons of the offer: start it, the plans, sign out. While it starts none takes a press.
///
/// The start is not the default button and takes no focus by itself: Enter starts a trial only after the person went
/// to it. Its key is its own, so the focus of the button that stood there before does not move onto it.
pub(super) fn actions(trial: Trial, days: u32, t: &Theme) -> El {
    let (start, start_words, rest) = if trial.starting {
        (ButtonState::Busy, "Starting your trial\u{2026}".to_string(), ButtonState::Disabled)
    } else {
        (ButtonState::Enabled, format!("Start {days}-day trial, no card"), ButtonState::Enabled)
    };
    col()
        .key("gate-actions")
        .w_full()
        .gap(space::S8)
        .mt(12.0)
        .child(
            button_in(START_KEY, &start_words, None, Variant::Primary, Size::Lg, start, t)
                .w_full()
                .on_press(|s: &mut State| ask_source(s, START_TRIAL, |source| source.start_trial())),
        )
        .child(
            button_in(
                PLANS_KEY,
                "See the plans on beebeeb.io",
                Some(&ic::EXTERNAL),
                Variant::Secondary,
                Size::Lg,
                rest,
                t,
            )
            .w_full()
            .label("See the plans on beebeeb.io, opens in your browser")
            .on_press(|s: &mut State| open_page(s, "plan")),
        )
        .child(
            button_in("gate-btn-2", "Sign out", None, Variant::Ghost, Size::Lg, rest, t)
                .w_full()
                .on_press(sign_out),
        )
}
