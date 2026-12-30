//! The keys other accounts left on this computer (W285): the Account page says how many accounts that were never
//! signed out here still have a key kept for them, with a "Remove…" row in the last group ("Sign out and delete"),
//! and asks before removing them. Nothing here names an account: only a number.

use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::account_set::{self as set, Look, Size};
use crate::ui::button::{self, ButtonState, Variant};
use crate::ui::settings_grid::{notice, row, End, Notice, NoticeTone, Row};
use crate::ui::skin::{self, Skin};
use crate::State;
use rune::El;

use super::source::AccountSource;
use super::Dialog;

/// When a removal left a key behind: the row's place says so, instead of the row.
pub(super) const NOT_ALL_REMOVED: &str = "Not everything could be removed. Try again.";

/// "PC" or "Mac": the word this system's computer goes by.
fn this_word() -> &'static str {
    match skin::current() {
        Skin::Mac => "Mac",
        Skin::Windows => "PC",
    }
}

/// The row's title: one account, or more.
pub(super) fn title_with(word: &str, n: usize) -> String {
    if n == 1 {
        format!("This {word} also keeps the key of 1 account that was never signed out here")
    } else {
        format!("This {word} also keeps the keys of {n} accounts that were never signed out here")
    }
}

/// The question's title.
pub(super) fn question_title(n: usize) -> String {
    if n == 1 {
        "Remove the key of 1 account?".into()
    } else {
        format!("Remove the keys of {n} accounts?")
    }
}

/// What removing it means, for the person who signs in to such an account here again.
pub(super) fn question_words(n: usize) -> &'static str {
    if n == 1 {
        "Whoever signs in to that account here again needs its password and, if asked, its 12 words. Make sure they are written down first. Your own account stays signed in."
    } else {
        "Whoever signs in to those accounts here again needs their password and, if asked, their 12 words. Make sure they are written down first. Your own account stays signed in."
    }
}

/// The row above "Sign out of Drive", or the failed line in its place. `None`: none kept, or not known.
pub(super) fn row_el(source: &dyn AccountSource, t: &Theme) -> Option<El> {
    let n = source.kept_keys().filter(|n| *n > 0)?;
    if source.kept_keys_failed() {
        // Asks the same question again, as the row did.
        let again = button::button(
            button::keys("notice-account-kept-keys-failed-action"),
            "Remove\u{2026}",
            None,
            Variant::Secondary,
            button::Size::Md,
            ButtonState::Enabled,
            t,
        )
        .on_press(move |s: &mut State| super::ask(s, Dialog::RemoveKeptKeys(n)));
        return Some(notice(
            "notice-account-kept-keys-failed",
            Notice {
                tone: NoticeTone::Error,
                text: NOT_ALL_REMOVED.into(),
                action: Some(again),
            },
            t,
        ));
    }
    Some(
        row(
            "row-account-kept-keys",
            Row::new(
                &ic::SHIELD,
                title_with(this_word(), n),
                End::Button {
                    label: "Remove".into(),
                    asks: true,
                },
            ),
            t,
        )
        .on_press(move |s: &mut State| super::ask(s, Dialog::RemoveKeptKeys(n))),
    )
}

/// The question over the page, when one is open.
pub(super) fn over(dialog: Option<&Dialog>, t: &Theme) -> Option<El> {
    match dialog {
        Some(Dialog::RemoveKeptKeys(n)) => Some(question(*n, t)),
        _ => None,
    }
}

/// "Remove the key of 1 account?": Cancel has the focus and Enter, and Remove is in the colour of a delete.
fn question(n: usize, t: &Theme) -> El {
    let title = question_title(n);
    let words = question_words(n);
    let remove = set::button("btn-1", "Remove", None, Look::Danger, Size::Medium, false, t)
        .label("Remove, destructive")
        .on_press(|s: &mut State| {
            s.account.dialog = None;
            if let Some(source) = s.account.source.as_mut() {
                source.remove_kept_keys();
            }
        });
    let cancel = set::button("btn-2", "Cancel", None, Look::Plain, Size::Medium, false, t)
        .default_button()
        .on_press(|s: &mut State| s.account.dialog = None);
    let foot = vec![(remove, false), (cancel, true)];
    set::dialog(&title, 440.0, &title, words, Vec::new(), foot, t)
        .modal(false, |s: &mut State| s.account.dialog = None)
}
