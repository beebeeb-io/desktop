//! Tests of Sign-in and security, the one page (`security_overview.rs`): what it says for a source that knows
//! everything, part, or nothing; and that nothing unbound can be pressed. Input is scripted, as in `tests.rs`.

use super::source::{BOARD_SIGN_OUT_REFUSED, BoardAccount, SecurityFacts, SignOutMode};
use super::tests::{asked, click, find, info, key, name, runtime, says, row_to, section, settle, tab_to, window};
use super::{Dialog, Pane, SettingsPane};
use crate::frames::settings::Intent;
use crate::{State, init};
use rune::{Key, Runtime};

#[test]
fn every_row_of_sign_in_and_security_goes_where_it_points() {
    // The pages of this lane open here; Esc goes back to Sign-in and security.
    for (row, pane) in [
        ("item-0-0", Pane::Password),
        ("item-0-1", Pane::TwoFactor),
        ("item-0-2", Pane::Passkeys),
        ("item-1-2", Pane::ApproveCode),
        ("item-2-3", Pane::Activity),
        ("item-4-0", Pane::Delete),
    ] {
        let mut rt = runtime("DW-S01");
        assert_eq!(info(&rt, row).role, "link", "{row}");
        row_to(&mut rt, row);
        key(&mut rt, Key::Enter);
        assert_eq!(rt.state.account.pane, pane, "{row}");
        assert_eq!(asked(&rt), Vec::new(), "{row}");
        // From a page with a field in focus Esc goes one step back. From a page without one
        // the shell takes Esc first and closes settings (the PR's request to the shell lane).
        if matches!(pane, Pane::Password | Pane::Delete) {
            key(&mut rt, Key::Escape);
            assert_eq!(rt.state.account.pane, Pane::Security, "{row}: Esc goes back");
        }
    }
    let mut rt = runtime("DW-S01");
    assert_eq!(says(&rt, "item-1-1-value"), "4 signed in");
    click(&mut rt, "item-1-1");
    assert_eq!(section(&rt), Some(SettingsPane::DevicesAndSessions));
    assert_eq!(says(&rt, "item-0-1-title"), "Anna's iPhone");
}

#[test]
fn the_score_and_every_state_are_on_the_one_page() {
    let rt = runtime("DW-S01");
    assert_eq!(says(&rt, "set-title"), "Sign-in and security");
    assert_eq!(says(&rt, "ring-head"), "7 of 7 security steps done");
    assert_eq!(says(&rt, "ring-label"), "7");
    assert_eq!(says(&rt, "ring-sub"), "Nothing to do.");
    assert!(
        find(&rt, "todo-0").is_none() && find(&rt, "todo-0-btn").is_none(),
        "nothing left: no to-do"
    );
    // Each subject says its state, and has the mark of a thing that is done.
    assert_eq!(says(&rt, "item-0-0-sub"), "Changed 3 weeks ago");
    assert_eq!(says(&rt, "item-0-1-sub"), "On · 6 of 8 backup codes left");
    assert_eq!(says(&rt, "item-0-2-sub"), "2 passkeys");
    for row in ["item-0-0", "item-0-1", "item-0-2"] {
        assert!(find(&rt, &format!("{row}-check")).is_some(), "{row}: done");
    }
    assert_eq!(
        name(&rt, "item-0-1"),
        "Two-factor authentication, On · 6 of 8 backup codes left, done"
    );
    // The last three, newest first, then the way to all of them.
    assert_eq!(says(&rt, "list-2-title"), "Recent sign-in activity");
    assert_eq!(says(&rt, "item-2-0-title"), "New sign-in on Anna-Laptop");
    assert_eq!(says(&rt, "item-2-2-title"), "Device approved: Anna's iPad");
    assert_eq!(says(&rt, "item-2-3-title"), "All sign-in activity");
    assert!(find(&rt, "item-2-4").is_none(), "three events and the link, no more");
    assert_eq!(info(&rt, "item-2-0").role, "listitem", "an event is text, not a link");
}

#[test]
fn the_checkups_frame_ids_lead_to_the_page() {
    // The checkup is not a screen any more: its ids show the page, so a link to one still arrives.
    for frame in ["DW-A84", "DW-A84a", "DW-A52"] {
        // Retired as frames (no scene of their own); still names `go` understands.
        assert!(!super::FRAMES.iter().any(|(id, _)| *id == frame), "{frame} is retired");
        let mut rt = runtime("DW-A51");
        rt.update(move |s, _| super::go(s, frame));
        settle(&mut rt);
        assert_eq!(rt.state.account.pane, Pane::Security, "{frame}");
        assert_eq!(section(&rt), Some(SettingsPane::Security), "{frame}");
        assert_eq!(says(&rt, "set-title"), "Sign-in and security", "{frame}");
    }
}

#[test]
fn one_thing_left_is_in_the_score_card_with_the_button_that_fixes_it() {
    let mut rt = runtime("DW-S01a");
    assert_eq!(says(&rt, "ring-head"), "6 of 7 security steps done");
    assert_eq!(says(&rt, "ring-label"), "6");
    assert_eq!(says(&rt, "ring-sub"), "One thing left to do.");
    assert_eq!(says(&rt, "todo-0-title"), "Add a passkey");
    assert_eq!(says(&rt, "todo-0-btn-label"), "Add");
    assert_eq!(name(&rt, "todo-0-btn"), "Add, Add a passkey");
    assert!(find(&rt, "todo-1").is_none(), "one thing");
    // The row of the thing that is left has no mark; the others keep theirs.
    assert_eq!(says(&rt, "item-0-2-sub"), "None added");
    assert!(find(&rt, "item-0-2-check").is_none());
    assert!(find(&rt, "item-0-1-check").is_some());
    // The button stays inside its card.
    let (card, button) = (info(&rt, "card-0").rect, info(&rt, "todo-0-btn").rect);
    assert!(
        button[0] + button[2] <= card[0] + card[2] - 17.9,
        "{button:?} inside {card:?}"
    );
    tab_to(&mut rt, "todo-0-btn");
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::Passkeys);
    assert_eq!(says(&rt, "empty-title"), "No passkeys yet");
}

/// The Security page on a source that says only what `change` leaves.
fn page_knowing(change: fn(SecurityFacts) -> SecurityFacts, sections_only: bool) -> Runtime<State> {
    let mut state = init();
    assert!(super::scene("DW-S01", &mut state));
    let source = BoardAccount::new().knowing(change);
    state.account.source = Some(Box::new(if sections_only { source.sections_only() } else { source }));
    window(state)
}

fn nothing_known(_: SecurityFacts) -> SecurityFacts {
    SecurityFacts::unknown()
}

fn every_text(rt: &Runtime<State>) -> String {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .map(|e| format!("{} {}", e.text.unwrap_or_default(), e.label.unwrap_or_default()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_source_that_knows_nothing_gets_no_score_no_mark_and_no_sample_value() {
    let rt = page_knowing(nothing_known, true);
    assert_eq!(says(&rt, "ring-head"), "Security score not known yet");
    assert_eq!(says(&rt, "ring-label"), "?");
    assert!(find(&rt, "todo-0").is_none());
    let text = every_text(&rt);
    for never in [
        "Nothing to do",
        " of 7",
        "of 0",
        "3 weeks",
        "backup codes",
        "passkeys",
        "Anna-Laptop",
        "4 signed in",
        "5 min",
    ] {
        assert!(!text.contains(never), "says {never:?}");
    }
    let checks: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.key)
        .filter(|k| k.ends_with("-check"))
        .collect();
    assert_eq!(checks, Vec::<String>::new(), "a mark for a state nobody read");
    // Pages nothing answers for have no row at all.
    assert!(find(&rt, "item-0-0").is_none());
    // With the pages answering, each part says it is not known.
    let rt = page_knowing(nothing_known, false);
    assert_eq!(says(&rt, "item-0-0-sub"), "Last change not known");
    assert_eq!(says(&rt, "item-0-1-sub"), "Not known");
    assert_eq!(says(&rt, "item-0-2-sub"), "Not known");
    assert_eq!(says(&rt, "item-1-1-value"), "Not known");
}

#[test]
fn factors_that_came_back_empty_are_no_score_either() {
    let rt = page_knowing(
        |all| SecurityFacts {
            factors: Some(Vec::new()),
            ..all
        },
        false,
    );
    assert_eq!(says(&rt, "ring-head"), "Security score not known yet");
    assert!(!every_text(&rt).contains("Nothing to do"));
    // With no factors the password row has no mark: "strong" was not read.
    assert!(find(&rt, "item-0-0-check").is_none());
    assert!(find(&rt, "item-0-1-check").is_some(), "two-factor is known on its own");
}

#[test]
fn nothing_that_is_not_bound_is_drawn() {
    let mut rt = page_knowing(nothing_known, true);
    // Every function this source has not bound is a row that is not there: no text that says so, no web detour.
    for row in [
        "item-0-0", "item-0-1", "item-0-2", "item-1-0", "item-1-2", "item-2-0", "item-3-0", "item-3-1",
        "item-4-0",
    ] {
        assert!(find(&rt, row).is_none(), "{row} is not drawn");
    }
    let text = every_text(&rt);
    for never in ["Not available", "on the web", "Approve on the web"] {
        assert!(!text.contains(never), "says {never:?}");
    }
    // Asked for by its frame id, the confirm or menu does not open: nothing undrawn holds the keyboard.
    for frame in ["DW-A57", "DW-A57a", "DW-0716"] {
        rt.update(move |s, _| super::go(s, frame));
        settle(&mut rt);
        assert_eq!(rt.state.account.dialog, None, "{frame}");
        assert!(find(&rt, "dlg").is_none() && find(&rt, "menu-0").is_none(), "{frame}");
    }
    assert_eq!(asked(&rt), Vec::new());
}

/// "Sign out of all Beebeeb apps" stays hidden while the source cannot do it (the engine: Drive is the one app),
/// and its confirm does not open when asked for by its frame id.
#[test]
fn sign_out_of_all_apps_is_hidden_while_the_source_cannot_do_it() {
    let mut rt = page_knowing(
        |all| SecurityFacts {
            can_sign_out: true,
            can_sign_out_all: false,
            ..all
        },
        false,
    );
    assert!(find(&rt, "item-3-0").is_some(), "this app can be signed out");
    assert!(find(&rt, "item-3-1").is_none(), "all apps is not drawn");
    assert!(!every_text(&rt).contains("all Beebeeb apps"));
    rt.update(|s, _| super::go(s, "DW-A57a"));
    settle(&mut rt);
    assert_eq!(rt.state.account.dialog, None);
    assert!(find(&rt, "dlg").is_none());
}

/// The page of a source that knows two-factor and how many are signed in, and answers for no page under it: a row
/// that leads to a page nothing answers for is not drawn (no "Not available yet" text in its place).
#[test]
fn a_row_for_a_page_nothing_answers_for_is_not_drawn() {
    let mut rt = runtime("DW-S01u");
    for row in ["item-0-0", "item-0-1", "item-0-2", "item-1-2", "item-2-3"] {
        assert!(find(&rt, row).is_none(), "{row} is not drawn");
    }
    assert!(!every_text(&rt).contains("Not available"), "no row says it is not available");
    // The board's source has App lock on; this page has no row for it, so its menu does not open either.
    rt.update(|s, _| super::go(s, "DW-0716"));
    settle(&mut rt);
    assert_eq!(rt.state.account.dialog, None);
}

/// A sign-in activity nobody read keeps its way to the page when the page answers.
#[test]
fn activity_that_was_not_read_still_leads_to_its_page() {
    let mut rt = page_knowing(|all| SecurityFacts { activity: None, ..all }, false);
    assert_eq!(name(&rt, "item-2-0"), "All sign-in activity, Not known");
    assert_eq!(info(&rt, "item-2-0").role, "link");
    tab_to(&mut rt, "item-2-0");
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::Activity);
}

/// The page is taller than the window. A page opened from a row low on it starts at its own top, also when
/// that page is itself taller than the window (a short window here, so the activity page is).
#[test]
fn a_page_opened_from_low_on_the_page_starts_at_its_top() {
    let mut state = init();
    assert!(super::scene("DW-S01", &mut state));
    let env = rune::Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, crate::view, (958.0, 360.0), env);
    rt.on_key = Some(crate::shell::host::on_key);
    rt.poll = Some(crate::shell::host::poll);
    rt.frame(0.0);
    let top = info(&rt, "set-title").rect[1];
    tab_to(&mut rt, "item-2-3");
    assert!(
        info(&rt, "set-title").rect[1] < top - 100.0,
        "the page scrolled to reach the row"
    );
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::Activity);
    // The activity page is taller than this window: an offset it inherited would stay.
    let last = info(&rt, "list-3-body").rect;
    assert!(last[1] + last[3] > 360.0, "the activity page does not fit: {last:?}");
    assert_eq!(
        info(&rt, "set-title").rect[1],
        top,
        "its heading is where a pane's heading is"
    );
}

fn sign_out_page(mode: SignOutMode) -> Runtime<State> {
    let mut state = init();
    assert!(super::scene("DW-S01", &mut state));
    state.account.source = Some(Box::new(BoardAccount::new().answering_sign_out(mode)));
    let mut rt = window(state);
    tab_to(&mut rt, "item-3-0");
    key(&mut rt, Key::Enter);
    assert_eq!(says(&rt, "dlg-title"), "Sign out of Drive?");
    rt
}

/// The confirm draws nothing of a sign-out before its answer: refused stays, says why, and nothing left.
#[test]
fn a_refused_sign_out_stays_on_the_confirm_and_says_why() {
    let mut rt = sign_out_page(SignOutMode::Refused);
    click(&mut rt, "btn-1");
    assert_eq!(rt.state.account.dialog, Some(Dialog::SignOutApp), "the confirm stays");
    assert_eq!(says(&rt, "dlg-text-0"), BOARD_SIGN_OUT_REFUSED);
    assert_eq!(asked(&rt), Vec::new(), "the sign-in screen was not asked for");
    assert_eq!(section(&rt), Some(SettingsPane::Security));
    // Cancel works; the next confirm starts with its own words again.
    click(&mut rt, "btn-2");
    assert_eq!(rt.state.account.dialog, None);
    tab_to(&mut rt, "item-3-0");
    key(&mut rt, Key::Enter);
    assert!(
        says(&rt, "dlg-text-0").starts_with(&beebeeb_engine::os_words::for_this_os("This signs out this PC only."))
    );
}

/// A sign-out that is out: the confirm says so, takes no press and no Esc, and nothing is shown as signed out.
#[test]
fn a_sign_out_on_its_way_waits_on_the_confirm() {
    let mut rt = sign_out_page(SignOutMode::After(u32::MAX));
    click(&mut rt, "btn-1");
    assert_eq!(rt.state.account.signing_out.waiting, Some(false));
    assert_eq!(says(&rt, "dlg-text-0"), super::security_overview::SIGNING_OUT);
    for press in ["btn-1", "btn-2"] {
        click(&mut rt, press);
        assert_eq!(
            rt.state.account.dialog,
            Some(Dialog::SignOutApp),
            "{press}: the confirm stays"
        );
    }
    key(&mut rt, Key::Escape);
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::SignOutApp),
        "Esc does not call it back"
    );
    // The lane's own key handler too (the confirm's own Esc is another layer).
    let escape = rune::KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    };
    rt.update(move |s, tx| assert!(super::on_key(s, &escape, tx)));
    settle(&mut rt);
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::SignOutApp),
        "nor through the lane's keys"
    );
    assert_eq!(asked(&rt), Vec::new(), "nothing is shown as signed out");
    assert_eq!(section(&rt), Some(SettingsPane::Security));
    // The session ends under it (a lock, another account): the wait ends with the flow.
    rt.update(|s, _| super::end_flows(s));
    settle(&mut rt);
    assert_eq!(rt.state.account.signing_out.waiting, None);
    assert!(find(&rt, "dlg").is_none());
    assert_eq!(asked(&rt), Vec::new());
}

/// The answer arrives later: only then does the window leave for the sign-in screen.
#[test]
fn a_sign_out_leaves_for_sign_in_only_when_its_answer_came() {
    let mut rt = sign_out_page(SignOutMode::After(60));
    click(&mut rt, "btn-1");
    assert_eq!(asked(&rt), Vec::new(), "after the press: nothing yet");
    assert_eq!(rt.state.account.signing_out.waiting, Some(false));
    assert_eq!(says(&rt, "dlg-text-0"), super::security_overview::SIGNING_OUT);
    for _ in 0..400 {
        if !asked(&rt).is_empty() {
            break;
        }
        rt.frame(0.3);
    }
    assert_eq!(asked(&rt), vec![Intent::Show("DW-A02")]);
    assert_eq!(rt.state.account.signing_out.waiting, None);
    assert_eq!(rt.state.account.dialog, None);
}

#[test]
fn two_factor_says_off_only_when_it_was_read_as_off() {
    let off = page_knowing(
        |all| SecurityFacts {
            two_factor: Some(false),
            backup_codes: None,
            ..all
        },
        false,
    );
    assert_eq!(says(&off, "item-0-1-sub"), "Off: your password alone signs you in");
    assert!(find(&off, "item-0-1-check").is_none());
    let on = page_knowing(
        |all| SecurityFacts {
            backup_codes: None,
            ..all
        },
        false,
    );
    assert_eq!(says(&on, "item-0-1-sub"), "On");
    assert!(find(&on, "item-0-1-check").is_some());
    let unknown = page_knowing(
        |all| SecurityFacts {
            two_factor: None,
            ..all
        },
        false,
    );
    assert_eq!(says(&unknown, "item-0-1-sub"), "Not known");
    assert!(find(&unknown, "item-0-1-check").is_none());
}

#[test]
fn a_to_do_whose_page_is_not_there_has_no_button() {
    // One thing is left and nothing answers for the page that fixes it: the to-do is said, with no button.
    let mut state = init();
    assert!(super::scene("DW-S01", &mut state));
    state.account.source = Some(Box::new(BoardAccount::new().without_passkeys().sections_only()));
    let rt = window(state);
    assert_eq!(says(&rt, "todo-0-title"), "Add a passkey");
    assert!(find(&rt, "todo-0-btn").is_none());
    assert!(find(&rt, "todo-0-value").is_none(), "no \"not available\" text either");
}

#[test]
fn security_logging_off_is_said_and_shows_no_event() {
    let mut state = init();
    assert!(super::scene("DW-S01", &mut state));
    state.account.source = Some(Box::new(BoardAccount::new().without_activity()));
    let mut rt = window(state);
    assert_eq!(says(&rt, "item-2-0-title"), "All sign-in activity");
    assert_eq!(
        says(&rt, "item-2-0-sub"),
        "Security logging is off: nothing is recorded"
    );
    assert!(find(&rt, "item-2-1").is_none());
    click(&mut rt, "item-2-0");
    assert_eq!(rt.state.account.pane, Pane::Activity);
}

/// DW-A82's scene uses the board's own sample date, not the flow fixture's.
#[test]
fn the_scheduled_deletion_scene_names_the_boards_date() {
    let mut state = init();
    assert!(super::scene("DW-A82", &mut state));
    let rt = window(state);
    assert_eq!(
        says(&rt, "set-sub"),
        "Your account will be deleted after 5 December at 18:42."
    );
}

/// An open editor holds unsaved changes: the confirm asks Save, Discard and sign out, or Cancel, and signs nothing out.
#[test]
fn a_sign_out_with_unsaved_changes_asks_save_discard_or_cancel() {
    let mut rt = sign_out_page(SignOutMode::Unsaved);
    click(&mut rt, "btn-1");
    assert_eq!(rt.state.account.dialog, Some(Dialog::SignOutApp), "the question stays");
    assert_eq!(says(&rt, "dlg-text-0"), "You have unsaved changes in an open document.");
    assert_eq!(name(&rt, "btn-1"), "Save");
    assert_eq!(name(&rt, "btn-2"), "Discard and sign out, destructive");
    assert_eq!(name(&rt, "btn-3"), "Cancel");
    assert_eq!(asked(&rt), Vec::new(), "nothing was signed out");
    // Cancel closes it; the next confirm starts clean.
    click(&mut rt, "btn-3");
    assert_eq!(rt.state.account.dialog, None);
    assert!(!rt.state.account.signing_out.unsaved);
    assert_eq!(asked(&rt), Vec::new());
}

/// Only an explicit Discard drops the changes: it signs out and leaves for the sign-in screen.
#[test]
fn a_sign_out_with_unsaved_changes_is_done_only_by_discard() {
    let mut rt = sign_out_page(SignOutMode::Unsaved);
    click(&mut rt, "btn-1");
    assert_eq!(asked(&rt), Vec::new());
    click(&mut rt, "btn-2");
    assert_eq!(asked(&rt), vec![Intent::Show("DW-A02")]);
}

/// Save with no editor to save in signs nothing out and says so.
#[test]
fn a_sign_out_save_that_cannot_be_asked_says_so_and_signs_nothing_out() {
    let mut rt = sign_out_page(SignOutMode::Unsaved);
    click(&mut rt, "btn-1");
    click(&mut rt, "btn-1");
    assert_eq!(says(&rt, "dlg-text-0"), super::security_overview::NOT_SAVED);
    assert_eq!(asked(&rt), Vec::new());
}

/// A pane with nothing to show says why: Loading while the first answer is out, what to do when nobody is signed
/// in, and the reason with a Try again when the read failed (never a blank or a finished-looking empty page).
#[test]
fn a_pane_without_an_answer_is_loading_empty_or_failed_with_a_retry() {
    use super::source::PaneState;
    let drawn = |state: PaneState| {
        let rt = rune::Runtime::new(
            state,
            |state: &PaneState, _: &mut rune::Cx<PaneState>| {
                let t = crate::theme::tokens::theme(false);
                super::state_pane(Pane::Security, *state, &t)
            },
            (600.0, 400.0),
            rune::Env {
                system_dark: false,
                scale: 1.0,
            },
        );
        let mut rt = rt;
        rt.frame(0.0);
        rt.elements()
            .into_iter()
            .map(|e| format!("{} {}", e.key.unwrap_or_default(), e.text.unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let loading = drawn(PaneState::Loading);
    assert!(loading.contains("loading-words"), "Loading says it is loading");
    let signed_out = drawn(PaneState::SignedOut);
    assert!(signed_out.contains("account-state-title") && signed_out.contains("Sign in and unlock"));
    assert!(!signed_out.contains("account-state-retry"), "nothing to retry: the person signs in");
    let failed = drawn(PaneState::Failed);
    assert!(failed.contains("account-state-retry"), "Try again is drawn");
    assert!(failed.contains("Beebeeb didn't answer."), "the reason is said");
}

/// Fix-all 2, item 15a (run-2 row "12-session | sign out"): the confirm said "This signs out Drive on this Mac only.
/// Drive, VPN, Chat and Mail stay signed in. ... signing in again opens it." The Mac app is Drive alone, and a
/// sign-in after a sign-out asks for the master key again (the sign-out removes the key this computer kept). It now
/// says: this computer only, the other devices stay, the data stays, and the key is asked for again.
#[test]
fn the_sign_out_confirm_says_what_the_sign_out_does_and_promises_no_other_app() {
    let rt = sign_out_page(SignOutMode::Refused);
    let words = says(&rt, "dlg-text-0");
    assert_eq!(
        words,
        beebeeb_engine::os_words::for_this_os(
            "This signs out this PC only. Your other devices stay signed in. Your data stays encrypted on this PC; \
             to open it again, sign in and enter your master key (12 words)."
        )
    );
    for product in ["VPN", "Chat", "Mail", "Pass", "Drive"] {
        assert!(!words.contains(product), "the confirm names {product}: {words}");
    }
    // The section's own line says the same, and names Drive once.
    let page = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        page.contains(&beebeeb_engine::os_words::for_this_os(
            "Signing out of Drive signs out this PC only."
        )),
        "{page}"
    );
}

/// The "all apps" confirm (drawn only where a source can do it) promises Drive and Pass alone, and the same key rule.
#[test]
fn the_all_apps_confirm_promises_no_app_this_one_does_not_have() {
    let rt = super::tests::runtime("DW-S02a");
    let words = says(&rt, "dlg-text-0");
    assert_eq!(
        words,
        beebeeb_engine::os_words::for_this_os(
            "Drive and Pass on this PC are signed out. Their data stays encrypted on this PC; to open it again, sign in \
             and enter your master key (12 words). Your other devices stay signed in."
        )
    );
    for product in ["VPN", "Chat", "Mail"] {
        assert!(!words.contains(product), "{words}");
    }
}

/// Fix-all 2, item 15c: "Confirm it's you" (the password step of Lock Beebeeb) is the account forms' field: a press on
/// its edge, where no text goes, puts the keyboard in the input, as a press on the text does.
#[test]
fn a_press_on_the_edge_of_the_confirm_its_you_field_puts_the_keyboard_in_it() {
    let (_, scene) = super::app_lock_password::SCENES
        .iter()
        .find(|(name, _)| *name == "APPLOCK-password")
        .expect("the step's scene");
    let mut state = init();
    scene(&mut state);
    let mut rt = window(state);
    tab_to(&mut rt, "btn-0");
    assert_ne!(
        rt.elements()
            .into_iter()
            .find(|e| e.focused)
            .and_then(|e| e.key)
            .as_deref(),
        Some(super::form::CURRENT_KEY)
    );
    let well = info(&rt, "field-0").rect;
    for (what, x) in [
        ("its left edge", well[0] + 2.0),
        ("its right edge", well[0] + well[2] - 2.0),
    ] {
        tab_to(&mut rt, "btn-0");
        let y = well[1] + well[3] / 2.0;
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert_eq!(
            rt.elements()
                .into_iter()
                .find(|e| e.focused)
                .and_then(|e| e.key)
                .as_deref(),
            Some(super::form::CURRENT_KEY),
            "a press on {what} of the password field leaves the keyboard elsewhere"
        );
    }
}

// ---- What the real engine says of an account, and while it is reading (`engine_host/account_security.rs`) ----

use super::source::{Factor, FactorKind};

/// What the engine says of an account with a verified mailbox, no authenticator and no passkey (Beebeeb's own
/// bodies for it are the engine's fixtures `security-score-api.json` and `security-api.json`): one step done, two left,
/// and the password's day as Beebeeb gave it.
fn a_verified_mailbox_and_nothing_else(all: SecurityFacts) -> SecurityFacts {
    let step = |kind, done, says: &str| Factor {
        kind,
        done,
        says: says.into(),
    };
    SecurityFacts {
        password_changed: Some("on 14 Dec 2026".into()),
        two_factor: Some(false),
        backup_codes: None,
        passkeys: Some(0),
        factors: Some(vec![
            step(FactorKind::EmailVerified, true, "Email verified"),
            step(FactorKind::TwoFactor, false, "Add a second factor"),
            step(FactorKind::Passkeys, false, "Add a passkey"),
        ]),
        reading: false,
        ..all
    }
}

/// Settings > Security said "Security score not known yet", "Last change not known" and "Not known" for an account
/// whose values Beebeeb had given: with them, the page says the score, which steps are left, the day and the passkeys.
#[test]
fn the_page_of_an_account_beebeeb_has_given_says_the_score_the_day_and_the_passkeys() {
    let mut rt = page_knowing(a_verified_mailbox_and_nothing_else, false);
    assert_eq!(says(&rt, "ring-head"), "1 of 3 security steps done");
    assert_eq!(says(&rt, "ring-label"), "1");
    assert_eq!(says(&rt, "ring-sub"), "2 things left to do.");
    assert_eq!(says(&rt, "todo-0-title"), "Add a second factor");
    assert_eq!(says(&rt, "todo-0-btn-label"), "Add");
    assert_eq!(says(&rt, "todo-1-title"), "Add a passkey");
    assert_eq!(says(&rt, "todo-1-btn-label"), "Add");
    assert!(find(&rt, "todo-2").is_none(), "two things");
    assert_eq!(says(&rt, "item-0-0-sub"), "Changed on 14 Dec 2026");
    assert_eq!(says(&rt, "item-0-1-sub"), "Off: your password alone signs you in");
    assert_eq!(says(&rt, "item-0-2-sub"), "None added");
    let text = every_text(&rt);
    for never in [
        "not known",
        "Not known",
        "Loading",
        "Nothing to do",
        "Nothing on this page is a guess",
    ] {
        assert!(!text.contains(never), "says {never:?}");
    }
    // The marks are for a thing that is done AND was read: none of the three rows is done.
    for row in ["item-0-0", "item-0-1", "item-0-2"] {
        assert!(find(&rt, &format!("{row}-check")).is_none(), "{row}: not done");
    }
    // The first button is the page's one primary action; it goes where the thing is fixed.
    tab_to(&mut rt, "todo-0-btn");
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::TwoFactorSetup);
}

/// A PC that cannot add a passkey (a Mac) still says the step is left, in the page's words, and draws no button
/// that would lead to "Passkeys are not available": a thing either works or is not offered.
#[test]
fn a_pc_that_cannot_add_a_passkey_says_the_step_and_offers_no_button_for_it() {
    let mut state = init();
    assert!(super::scene("DW-S01", &mut state));
    state.account.source = Some(Box::new(
        BoardAccount::new()
            .knowing(a_verified_mailbox_and_nothing_else)
            .without_passkey_dialog(),
    ));
    let rt = window(state);
    assert_eq!(says(&rt, "ring-sub"), "2 things left to do.");
    assert_eq!(says(&rt, "todo-1-title"), "Add a passkey");
    assert!(find(&rt, "todo-0-btn").is_some(), "the second factor can be added here");
    assert!(find(&rt, "todo-1-btn").is_none(), "a passkey cannot");
}

/// While the source is reading its own values, a part that is not known says it is loading: the card, the day, the
/// authenticator and the passkeys. Never "not known" for what is on its way, and nothing counted as done.
#[test]
fn while_the_source_is_reading_the_parts_that_are_not_known_say_loading() {
    let rt = page_knowing(
        |_| SecurityFacts {
            reading: true,
            ..SecurityFacts::unknown()
        },
        false,
    );
    assert_eq!(says(&rt, "ring-head"), "Loading your security score");
    assert_eq!(says(&rt, "ring-label"), "\u{2026}");
    assert_eq!(
        says(&rt, "ring-sub"),
        "Asking Beebeeb which steps are done. Nothing on this page is a guess."
    );
    for row in ["item-0-0-sub", "item-0-1-sub", "item-0-2-sub"] {
        assert_eq!(says(&rt, row), "Loading", "{row}");
    }
    assert!(find(&rt, "todo-0").is_none(), "nothing is counted");
    let text = every_text(&rt);
    for never in [
        "Security score not known yet",
        "Last change not known",
        "Nothing to do",
        " of ",
    ] {
        assert!(!text.contains(never), "says {never:?}");
    }
    let checks: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.key)
        .filter(|k| k.ends_with("-check"))
        .collect();
    assert_eq!(checks, Vec::<String>::new(), "a mark for a state nobody read");
}

/// "Loading" is for what is not known: a part the source did read is drawn as read, whatever else is out.
#[test]
fn what_is_known_is_drawn_as_known_while_the_source_reads_again() {
    let rt = page_knowing(|all| SecurityFacts { reading: true, ..all }, false);
    assert_eq!(says(&rt, "ring-head"), "7 of 7 security steps done");
    assert_eq!(says(&rt, "item-0-0-sub"), "Changed 3 weeks ago");
    assert_eq!(says(&rt, "item-0-2-sub"), "2 passkeys");
    assert!(!every_text(&rt).contains("Loading"));
}
