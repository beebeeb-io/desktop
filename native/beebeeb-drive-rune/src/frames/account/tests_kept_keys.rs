//! Tests of the kept keys row (W285) on the Account page: one and several accounts, the words on this system,
//! none and not known, the question (Enter is Cancel), Remove, and a removal that left a key behind.

use super::kept_keys::{question_title, question_words, title_with};
use super::source::BoardAccount;
use super::tests::{click, find, info, key, name, part, runtime, says, tab_to, window};
use crate::ui::skin::{self, Skin};
use crate::{init, State};
use rune::{Key, Runtime};

/// A window on the Account page with `source` answering.
fn with_source(source: BoardAccount) -> Runtime<State> {
    let mut state = init();
    state.account.source = Some(Box::new(source));
    super::go(&mut state, "DW-A51");
    window(state)
}

fn every_text(rt: &Runtime<State>) -> String {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn this_word() -> &'static str {
    match skin::current() {
        Skin::Mac => "Mac",
        Skin::Windows => "PC",
    }
}

#[test]
fn one_account_kept_is_a_row_above_sign_out_with_remove() {
    let rt = with_source(BoardAccount::new().keeping_keys(Some(1)));
    assert_eq!(
        part(&rt, "row-account-kept-keys", "title"),
        title_with(this_word(), 1)
    );
    assert!(every_text(&rt).contains("Remove\u{2026}"));
    assert_eq!(part(&rt, "row-account-sign-out", "title"), "Sign out of Drive");
    assert!(
        info(&rt, "row-account-kept-keys").rect[1] < info(&rt, "row-account-sign-out").rect[1],
        "the row stands above Sign out of Drive"
    );
}

#[test]
fn several_accounts_kept_say_the_keys_of_n_accounts() {
    let rt = with_source(BoardAccount::new().keeping_keys(Some(3)));
    assert_eq!(
        part(&rt, "row-account-kept-keys", "title"),
        title_with(this_word(), 3)
    );
}

#[test]
fn the_words_on_a_pc_and_a_mac() {
    assert_eq!(
        title_with("PC", 1),
        "This PC also keeps the key of 1 account that was never signed out here"
    );
    assert_eq!(
        title_with("Mac", 1),
        "This Mac also keeps the key of 1 account that was never signed out here"
    );
    assert_eq!(
        title_with("PC", 3),
        "This PC also keeps the keys of 3 accounts that were never signed out here"
    );
    assert_eq!(
        title_with("Mac", 3),
        "This Mac also keeps the keys of 3 accounts that were never signed out here"
    );
    assert_eq!(question_title(1), "Remove the key of 1 account?");
    assert_eq!(question_title(3), "Remove the keys of 3 accounts?");
    assert_eq!(
        question_words(1),
        "Whoever signs in to that account here again needs its password and, if asked, its 12 words. Make sure they are written down first. Your own account stays signed in."
    );
    assert_eq!(
        question_words(3),
        "Whoever signs in to those accounts here again needs their password and, if asked, their 12 words. Make sure they are written down first. Your own account stays signed in."
    );
}

#[test]
fn none_or_not_known_draws_no_row() {
    for source in [
        BoardAccount::new().keeping_keys(Some(0)),
        BoardAccount::new().keeping_keys(None),
    ] {
        let rt = with_source(source);
        assert!(find(&rt, "row-account-kept-keys").is_none());
    }
    let rt = runtime("DW-A51");
    assert!(find(&rt, "row-account-kept-keys").is_none());
}

#[test]
fn the_question_asks_first_and_enter_is_cancel() {
    let mut rt = with_source(BoardAccount::new().keeping_keys(Some(1)));
    tab_to(&mut rt, "row-account-kept-keys");
    key(&mut rt, Key::Enter);
    assert_eq!(name(&rt, "dlg"), "Remove the key of 1 account?");
    assert_eq!(says(&rt, "dlg-text-0"), question_words(1));
    assert_eq!(says(&rt, "btn-1-label"), "Remove");
    assert_eq!(says(&rt, "btn-2-label"), "Cancel");
    // Enter does nothing: Cancel has the focus.
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.dialog, None);
    assert!(find(&rt, "row-account-kept-keys").is_some());

    tab_to(&mut rt, "row-account-kept-keys");
    key(&mut rt, Key::Enter);
    tab_to(&mut rt, "btn-1");
    key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.account.dialog, None);
    assert!(find(&rt, "row-account-kept-keys").is_none(), "the line is gone");
}

#[test]
fn a_removal_that_left_a_key_says_so_in_the_rows_place() {
    let mut rt = with_source(BoardAccount::new().keeping_keys(Some(3)).kept_keys_stay());
    tab_to(&mut rt, "row-account-kept-keys");
    key(&mut rt, Key::Enter);
    assert_eq!(name(&rt, "dlg"), "Remove the keys of 3 accounts?");
    click(&mut rt, "btn-1");
    assert_eq!(rt.state.account.dialog, None);
    assert!(find(&rt, "row-account-kept-keys").is_none());
    assert!(find(&rt, "notice-account-kept-keys-failed").is_some());
    assert!(every_text(&rt).contains("Not everything could be removed. Try again."));
    // Trying again asks the same question.
    click(&mut rt, "notice-account-kept-keys-failed-action");
    assert_eq!(name(&rt, "dlg"), "Remove the keys of 3 accounts?");
}
