//! Tests of Sign-in and security, the one page (`security_overview.rs`): what it says for a source that knows
//! everything, part, or nothing; and that nothing unbound can be pressed. Input is scripted, as in `tests.rs`.

use super::source::{BoardAccount, SecurityFacts, SignOutMode, BOARD_SIGN_OUT_REFUSED};
use super::tests::{asked, click, find, info, key, name, row_to, runtime, says, section, settle, tab_to, window};
use super::{Dialog, Pane, SettingsPane};
use crate::frames::settings::Intent;
use crate::{init, State};
use rune::{Key, Runtime};

/// Every row of Security that opens a page is ONE control (a link) and opens that page; nothing else is a link.
#[test]
fn every_row_of_security_goes_where_it_points() {
    for (row, pane) in [
        ("row-security-password", Pane::Password),
        ("row-security-two-factor", Pane::TwoFactor),
        ("row-security-passkeys", Pane::Passkeys),
        ("row-security-approve", Pane::ApproveCode),
        ("row-security-activity", Pane::Activity),
    ] {
        let mut rt = runtime("DW-S01");
        assert_eq!(info(&rt, row).role, "link", "{row}");
        row_to(&mut rt, row);
        key(&mut rt, Key::Enter);
        assert_eq!(rt.state.account.pane, pane, "{row}");
        assert_eq!(asked(&rt), Vec::new(), "{row}");
    }
    let mut rt = runtime("DW-S01");
    assert_eq!(says(&rt, "row-security-devices-value"), "4 signed in");
    tab_to(&mut rt, "row-security-devices");
    key(&mut rt, Key::Enter);
    assert_eq!(section(&rt), Some(SettingsPane::DevicesAndSessions));
    assert_eq!(says(&rt, "dev-0-title"), "Anna's iPhone");
}

#[test]
fn the_summary_and_every_state_are_on_the_one_page() {
    let rt = runtime("DW-S01");
    assert_eq!(says(&rt, "set-title"), "Security");
    assert_eq!(says(&rt, "summary-security-title"), "7 of 7 security steps done");
    assert_eq!(says(&rt, "summary-security-line"), "Nothing to do.");
    assert!(find(&rt, "group-security-todo").is_none(), "nothing left: no to-do");
    // Each subject says its state in words: no mark, no mono text.
    assert_eq!(says(&rt, "row-security-password-desc"), "Changed 3 weeks ago");
    assert_eq!(says(&rt, "row-security-two-factor-value"), "On");
    assert_eq!(says(&rt, "row-security-two-factor-desc"), "6 of 8 backup codes left");
    assert_eq!(says(&rt, "row-security-passkeys-value"), "2");
    assert_eq!(
        name(&rt, "row-security-two-factor"),
        "Two-factor authentication, 6 of 8 backup codes left"
    );
    // The last sign-in is one row; the events are the Sign-in activity page's.
    assert_eq!(says(&rt, "row-security-activity-title"), "Sign-in activity");
    assert!(find(&rt, "row-activity-0-0").is_none(), "no event list on this page");
    // Sign out and Delete are Account's now (set-03): no row for them here.
    let text = every_text(&rt);
    for never in ["Sign out of Drive", "Delete your Beebeeb account"] {
        assert!(!text.contains(never), "says {never:?}");
    }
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
        assert_eq!(says(&rt, "set-title"), "Security", "{frame}");
    }
}

#[test]
fn one_thing_left_is_in_the_to_do_group_with_the_button_that_fixes_it() {
    let mut rt = runtime("DW-S01a");
    assert_eq!(says(&rt, "summary-security-title"), "6 of 7 security steps done");
    assert_eq!(says(&rt, "summary-security-line"), "One thing left to do.");
    assert_eq!(says(&rt, "group-security-todo-title"), "To do");
    assert_eq!(says(&rt, "row-security-todo-passkeys-title"), "Passkeys");
    assert_eq!(says(&rt, "row-security-todo-passkeys-btn-label"), "Add");
    assert_eq!(name(&rt, "row-security-todo-passkeys-btn"), "Add, Add a passkey");
    assert!(find(&rt, "row-security-todo-two-factor").is_none(), "one thing");
    // The row of the thing that is left says it is none; the others say what they hold.
    assert_eq!(says(&rt, "row-security-passkeys-value"), "None");
    // The button ends at -16 of its card.
    let (card, button) = (
        info(&rt, "group-security-todo-card").rect,
        info(&rt, "row-security-todo-passkeys-btn").rect,
    );
    assert!(
        (button[0] + button[2] - (card[0] + card[2] - 16.0)).abs() < 0.5,
        "{button:?} in {card:?}"
    );
    tab_to(&mut rt, "row-security-todo-passkeys-btn");
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::Passkeys);
    assert!(find(&rt, "passkeys-empty").is_some(), "the empty card");
    assert_eq!(says(&rt, "passkeys-empty-what"), "No passkeys yet");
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
    assert_eq!(says(&rt, "summary-security-title"), "Security score not known yet");
    assert!(find(&rt, "group-security-todo").is_none());
    let text = every_text(&rt);
    for never in [
        "Nothing to do.",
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
    // Pages nothing answers for have no row at all.
    assert!(find(&rt, "row-security-password").is_none());
    // With the pages answering, each part says it is not known.
    let rt = page_knowing(nothing_known, false);
    assert_eq!(says(&rt, "row-security-password-desc"), "Last change not known");
    assert_eq!(says(&rt, "row-security-two-factor-value"), "Not known");
    assert_eq!(says(&rt, "row-security-passkeys-value"), "Not known");
    assert_eq!(says(&rt, "row-security-devices-value"), "Not known");
    assert_eq!(says(&rt, "row-security-activity-value"), "Not known");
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
    assert_eq!(says(&rt, "summary-security-title"), "Security score not known yet");
    assert!(!every_text(&rt).contains("Nothing to do"));
    assert_eq!(
        says(&rt, "row-security-two-factor-value"),
        "On",
        "two-factor is known on its own"
    );
}

#[test]
fn nothing_that_is_not_bound_is_drawn() {
    let mut rt = page_knowing(nothing_known, true);
    // Every function this source has not bound is a row that is not there: no text that says so, no web detour.
    for row in [
        "row-security-password",
        "row-security-two-factor",
        "row-security-passkeys",
        "row-security-lock",
        "row-security-approve",
        "row-security-activity",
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

/// "Sign out of all Beebeeb apps" stays hidden while the source cannot do it (the engine: Drive is the one app): its
/// confirm does not open when asked for by its frame id.
#[test]
fn sign_out_of_all_apps_does_not_open_while_the_source_cannot_do_it() {
    let mut rt = page_knowing(
        |all| SecurityFacts {
            can_sign_out: true,
            can_sign_out_all: false,
            ..all
        },
        false,
    );
    rt.update(|s, _| super::go(s, "DW-A57"));
    settle(&mut rt);
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::SignOutApp),
        "this app can be signed out"
    );
    rt.update(|s, _| super::go(s, "DW-A57a"));
    settle(&mut rt);
    assert_eq!(rt.state.account.dialog, None);
    assert!(find(&rt, "dlg").is_none());
}

#[test]
fn a_row_for_a_page_nothing_answers_for_is_not_drawn() {
    let mut rt = runtime("DW-S01u");
    for row in [
        "row-security-password",
        "row-security-passkeys",
        "row-security-approve",
        "row-security-activity",
    ] {
        assert!(find(&rt, row).is_none(), "{row} is not drawn");
    }
    assert!(
        !every_text(&rt).contains("Not available"),
        "no row says it is not available"
    );
    // This source gives no app lock facts: no row, and its menu does not open either.
    assert!(find(&rt, "row-security-lock").is_none(), "no app lock facts, no row");
    rt.update(|s, _| super::go(s, "DW-0716"));
    settle(&mut rt);
    assert_eq!(
        rt.state.account.dialog, None,
        "this source gives no app lock facts: no menu"
    );
}

/// A sign-in activity nobody read keeps its way to the page when the page answers.
#[test]
fn activity_that_was_not_read_still_leads_to_its_page() {
    let mut rt = page_knowing(|all| SecurityFacts { activity: None, ..all }, false);
    assert_eq!(says(&rt, "row-security-activity-value"), "Not known");
    assert_eq!(info(&rt, "row-security-activity").role, "link");
    tab_to(&mut rt, "row-security-activity");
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
    tab_to(&mut rt, "row-security-activity");
    assert!(
        info(&rt, "set-title").rect[1] < top - 100.0,
        "the page scrolled to reach the row"
    );
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::Activity);
    // The activity page is taller than this window: an offset it inherited would stay.
    let last = info(&rt, "activity-2-note").rect;
    assert!(last[1] + last[3] > 360.0, "the activity page does not fit: {last:?}");
    // Where a pane's heading is (the Activity page's own, a few points off Security's): not the earlier scroll.
    assert!(
        (info(&rt, "set-title").rect[1] - top).abs() < 12.0,
        "its heading is where a pane's heading is, not scrolled"
    );
}

fn sign_out_page(mode: SignOutMode) -> Runtime<State> {
    let mut state = init();
    assert!(super::scene("DW-S01", &mut state));
    state.account.source = Some(Box::new(BoardAccount::new().answering_sign_out(mode)));
    let mut rt = window(state);
    // The rows that opened it are Account's now (set-03); the confirm opens by its frame id.
    rt.update(|s, _| super::go(s, "DW-A57"));
    settle(&mut rt);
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
    assert_eq!(section(&rt), Some(SettingsPane::Account), "the confirm is over Account");
    // Cancel works; the next confirm starts with its own words again.
    click(&mut rt, "btn-2");
    assert_eq!(rt.state.account.dialog, None);
    rt.update(|s, _| super::go(s, "DW-A57"));
    settle(&mut rt);
    assert!(says(&rt, "dlg-text-0").starts_with(&beebeeb_engine::os_words::for_this_os("This signs out this PC only.")));
}

/// A sign-out that is out: the confirm says so, takes no press and no Esc, and nothing is shown as signed out.
#[test]
fn a_sign_out_on_its_way_waits_on_the_confirm() {
    let mut rt = sign_out_page(SignOutMode::After(u32::MAX));
    click(&mut rt, "btn-1");
    assert_eq!(rt.state.account.signing_out.waiting, Some(false));
    assert_eq!(says(&rt, "dlg-text-0"), super::sign_out::SIGNING_OUT);
    // While it is out the action is disabled; the other button is Close, which hides the confirm only.
    click(&mut rt, "btn-1");
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::SignOutApp),
        "btn-1: the confirm stays"
    );
    assert_eq!(says(&rt, "btn-2-label"), "Close");
    assert_eq!(asked(&rt), Vec::new(), "nothing is shown as signed out");
    click(&mut rt, "btn-2");
    assert_eq!(rt.state.account.dialog, None, "Close hides the confirm");
    assert_eq!(
        rt.state.account.signing_out.waiting,
        Some(false),
        "the sign-out goes on and ends as it ends"
    );
    assert_eq!(asked(&rt), Vec::new(), "nothing is shown as signed out");
    assert_eq!(section(&rt), Some(SettingsPane::Account), "the confirm is over Account");
    // Asked for again, the busy confirm is drawn again; the session ends under it (a lock, another account):
    // the wait ends with the flow.
    rt.update(|s, _| super::go(s, "DW-A57"));
    settle(&mut rt);
    assert_eq!(says(&rt, "dlg-text-0"), super::sign_out::SIGNING_OUT);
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
    assert_eq!(says(&rt, "dlg-text-0"), super::sign_out::SIGNING_OUT);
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
    assert_eq!(says(&off, "row-security-two-factor-value"), "Off");
    assert_eq!(
        says(&off, "row-security-two-factor-desc"),
        "Your password alone signs you in"
    );
    let on = page_knowing(
        |all| SecurityFacts {
            backup_codes: None,
            ..all
        },
        false,
    );
    assert_eq!(says(&on, "row-security-two-factor-value"), "On");
    assert!(
        find(&on, "row-security-two-factor-desc").is_none(),
        "no codes read, none said"
    );
    let unknown = page_knowing(
        |all| SecurityFacts {
            two_factor: None,
            ..all
        },
        false,
    );
    assert_eq!(says(&unknown, "row-security-two-factor-value"), "Not known");
}

#[test]
fn a_to_do_whose_page_is_not_there_has_no_button() {
    // One thing is left and nothing answers for the page that fixes it: the to-do is said, with no button.
    let mut state = init();
    assert!(super::scene("DW-S01", &mut state));
    state.account.source = Some(Box::new(BoardAccount::new().without_passkeys().sections_only()));
    let rt = window(state);
    assert!(
        find(&rt, "row-security-todo-passkeys").is_none(),
        "no action, no to-do row"
    );
    assert!(find(&rt, "row-security-todo-passkeys-btn").is_none());
}

#[test]
fn security_logging_off_is_said_and_shows_no_event() {
    let mut state = init();
    assert!(super::scene("DW-S01", &mut state));
    state.account.source = Some(Box::new(BoardAccount::new().without_activity()));
    let mut rt = window(state);
    assert_eq!(says(&rt, "row-security-activity-title"), "Sign-in activity");
    assert_eq!(
        says(&rt, "row-security-activity-desc"),
        "Security logging is off: nothing is recorded"
    );
    tab_to(&mut rt, "row-security-activity");
    key(&mut rt, Key::Enter);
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

/// Something typed while the sign-out was out refuses it: over Settings the question is up again, though the confirm
/// was closed; elsewhere the open document says it.
#[test]
fn a_sign_out_refused_later_for_unsaved_changes_is_said_where_the_person_is() {
    use super::source::SignOutAnswer;
    use crate::shell::app::{Event, Route, Section};
    use crate::frames::viewers::{source::FixtureViewerSource, source::board, Ui};
    let mut rt = sign_out_page(SignOutMode::After(u32::MAX));
    rt.update(|s, _| {
        s.account.dialog = None;
        super::sign_out::settle_late(s, false, SignOutAnswer::Unsaved);
        assert_eq!(s.account.dialog, Some(Dialog::SignOutApp));
        assert!(s.account.signing_out.unsaved);

        crate::shell::host::dispatch(s, Event::Navigate(Route::section(Section::Files)));
        s.viewer.ui = Ui::open(Box::new(FixtureViewerSource::new()), board::NOTES).ok();
        super::sign_out::settle_late(s, false, SignOutAnswer::Unsaved);
        assert_eq!(s.account.dialog, None);
        let toast = s.viewer.ui.as_ref().and_then(|ui| ui.toast.clone());
        assert_eq!(toast.as_deref(), Some("Not signed out: Meeting notes 4 Nov.md has unsaved changes."));
    });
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
    assert_eq!(says(&rt, "dlg-text-0"), super::sign_out::NOT_SAVED);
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
    assert!(
        !signed_out.contains("account-state-retry"),
        "nothing to retry: the person signs in"
    );
    let failed = drawn(PaneState::Failed);
    assert!(failed.contains("account-state-retry"), "Try again is drawn");
    assert!(failed.contains("Beebeeb didn't answer."), "the reason is said");
}

/// While Account is being read, the address this computer knows stands at once; without one the page is its grey
/// shape alone.
#[test]
fn account_shows_the_known_address_while_it_loads() {
    let drawn = |email: Option<&'static str>| {
        let mut rt = rune::Runtime::new(
            email,
            |email: &Option<&'static str>, _: &mut rune::Cx<Option<&'static str>>| {
                let t = crate::theme::tokens::theme(false);
                super::overview::loading(*email, &t)
            },
            (600.0, 400.0),
            rune::Env {
                system_dark: false,
                scale: 1.0,
            },
        );
        rt.frame(0.0);
        rt.elements()
            .into_iter()
            .map(|e| format!("{} {}", e.key.unwrap_or_default(), e.text.unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let known = drawn(Some("anna@example.eu"));
    assert!(known.contains("anna@example.eu") && known.contains("Sign-in email"));
    assert!(known.contains("skeleton"), "the plan is still being read");
    let unknown = drawn(None);
    assert!(unknown.contains("skeleton"));
    assert!(!unknown.contains("Sign-in email"));
}

/// Fix-all 2, item 15a (run-2 row "12-session | sign out"): the confirm said "This signs out Drive on this Mac only.
/// Drive, VPN, Chat and Mail stay signed in. ... signing in again opens it." The Mac app is Drive alone, and a
/// sign-in after a sign-out asks for the master key again (the sign-out removes the key this computer kept). It now
/// says: this computer only, the other devices stay, and the key is asked for again. It also said the data "stays
/// encrypted" (M5): downloaded files are ordinary files and stay readable, and the confirm says that. A Mac's
/// sign-out removes the Finder location and macOS keeps only what was not sent yet.
#[test]
fn the_sign_out_confirm_says_what_the_sign_out_does_and_promises_no_other_app() {
    let rt = sign_out_page(SignOutMode::Refused);
    let words = says(&rt, "dlg-text-0");
    assert_eq!(
        words,
        beebeeb_engine::os_words::for_this_os(&format!(
            "This signs out this PC only. Your other devices stay signed in. {STAYS_READABLE} To use Beebeeb here \
             again, sign in and enter your master key (12 words)."
        ))
    );
    assert!(!words.contains("encrypted"), "{words}");
    for product in ["VPN", "Chat", "Mail", "Pass", "Drive"] {
        assert!(!words.contains(product), "the confirm names {product}: {words}");
    }
}

/// What a sign-out leaves readable, as both confirms say it.
const STAYS_READABLE: &str = if cfg!(target_os = "macos") {
    "Files in Finder with changes that were not sent yet stay on this Mac and can be opened without signing in. What you saved in Beebeeb itself and was not sent yet is sent when you sign in again."
} else {
    "Files you downloaded or opened stay on this PC and can be opened without signing in."
};

/// M5, the other device's side: a remote sign-out removes no file there, and the confirm does not call what stays
/// encrypted.
#[test]
fn the_device_sign_out_confirm_says_downloaded_files_can_stay_readable_there() {
    let rt = super::tests::runtime("DW-A56");
    let words = says(&rt, "dlg-text-0");
    assert!(
        words.ends_with("Files already downloaded on that device can stay readable there until they are removed."),
        "{words}"
    );
    assert!(!words.contains("encrypted"), "{words}");
}

/// The "all apps" confirm (drawn only where a source can do it) promises Drive and Pass alone, and the same key rule.
#[test]
fn the_all_apps_confirm_promises_no_app_this_one_does_not_have() {
    use super::source::{ProductKind, ProductState};
    let rt = super::tests::runtime("DW-S02a");
    let words = says(&rt, "dlg-text-0");
    let products = rt.state.account.source.as_deref().expect("the fixture").products();
    // This app, and every other app that is signed in on this computer: those are the ones it names.
    let named: Vec<&str> = std::iter::once("Drive")
        .chain(
            products
                .iter()
                .filter(|(kind, state)| *kind != ProductKind::Drive && *state == ProductState::SignedIn)
                .map(|(kind, _)| kind.label()),
        )
        .collect();
    assert!(named.len() > 1, "the board has another app signed in: {products:?}");
    assert!(
        words.contains(&beebeeb_engine::os_words::for_this_os(STAYS_READABLE)),
        "{words}"
    );
    assert!(!words.contains("encrypted"), "{words}");
    assert!(
        words.starts_with(&format!("{} on ", named.join(" and "))),
        "it names the apps that are signed in: {words}"
    );
    for kind in [
        ProductKind::Pass,
        ProductKind::Vpn,
        ProductKind::Chat,
        ProductKind::Mail,
    ] {
        if !named.contains(&kind.label()) {
            assert!(!words.contains(kind.label()), "{words}");
        }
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
    assert_eq!(says(&rt, "summary-security-title"), "1 of 3 security steps done");
    assert_eq!(says(&rt, "summary-security-line"), "Two things left to do.");
    assert_eq!(
        says(&rt, "row-security-todo-two-factor-title"),
        "Two-factor authentication"
    );
    assert_eq!(says(&rt, "row-security-todo-two-factor-btn-label"), "Add");
    assert_eq!(says(&rt, "row-security-todo-passkeys-title"), "Passkeys");
    assert_eq!(says(&rt, "row-security-todo-passkeys-btn-label"), "Add");
    assert!(find(&rt, "row-security-todo-email").is_none(), "two things");
    assert_eq!(says(&rt, "row-security-password-desc"), "Changed on 14 Dec 2026");
    assert_eq!(says(&rt, "row-security-two-factor-value"), "Off");
    assert_eq!(says(&rt, "row-security-passkeys-value"), "None");
    let text = every_text(&rt);
    for never in [
        "not known",
        "Not known",
        "Loading",
        "Nothing to do.",
        "Nothing on this page is a guess",
    ] {
        assert!(!text.contains(never), "says {never:?}");
    }
    // The first button is the page's one primary action; it goes where the thing is fixed.
    tab_to(&mut rt, "row-security-todo-two-factor-btn");
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::TwoFactorSetup);
}

/// M7: Beebeeb leaves a step out when it cannot vouch for it (an unconfirmed master key, a device it does not
/// recognize, and the password it never sees). The page counts only the steps it was told: none of the others is
/// drawn as done or counted as done.
#[test]
fn a_step_beebeeb_left_out_is_not_counted_as_done() {
    fn three_of_three(all: SecurityFacts) -> SecurityFacts {
        let mut facts = a_verified_mailbox_and_nothing_else(all);
        for step in facts.factors.iter_mut().flatten() {
            step.done = true;
        }
        facts
    }
    let rt = page_knowing(three_of_three, false);
    assert_eq!(says(&rt, "summary-security-title"), "3 of 3 security steps done");
    assert_eq!(
        says(&rt, "summary-security-line"),
        "Nothing left of the steps Beebeeb can check."
    );
    let text = every_text(&rt);
    for never in ["of 7", "Every device is recognized"] {
        assert!(!text.contains(never), "says {never:?}");
    }
}

/// A PC that cannot add a passkey (a Mac) draws no row and no button for it; the score line still counts the step
/// (n of N done adds up with what is left) and says that one cannot be done here.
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
    // Two steps are left (the title says 1 of 3 done); only one can be done here, and the line says so.
    assert_eq!(
        says(&rt, "summary-security-line"),
        "Two things left to do. One can't be done in this app."
    );
    assert!(
        find(&rt, "row-security-todo-passkeys").is_none(),
        "no action here: no to-do row"
    );
    assert!(
        find(&rt, "row-security-todo-two-factor-btn").is_some(),
        "the second factor can be added here"
    );
    assert!(
        find(&rt, "row-security-todo-passkeys-btn").is_none(),
        "a passkey cannot"
    );
}

/// While the source is reading and knows nothing, the page is its own shape in grey: no score, no count, no "not known".
/// A part it knows is drawn as known while the rest says Loading.
#[test]
fn while_the_source_is_reading_the_parts_that_are_not_known_say_loading() {
    let rt = page_knowing(
        |_| SecurityFacts {
            reading: true,
            ..SecurityFacts::unknown()
        },
        false,
    );
    assert!(find(&rt, "skeleton").is_some(), "the page's shape");
    assert_eq!(says(&rt, "set-title"), "Security", "the title is there at once");
    assert!(find(&rt, "summary-security").is_none() && find(&rt, "row-security-password").is_none());
    let text = every_text(&rt);
    for never in ["not known", "Not known", "Nothing to do", " of "] {
        assert!(!text.contains(never), "says {never:?}");
    }
    let rt = page_knowing(
        |_| SecurityFacts {
            reading: true,
            two_factor: Some(true),
            ..SecurityFacts::unknown()
        },
        false,
    );
    assert!(find(&rt, "skeleton").is_none(), "something is known: the page is drawn");
    assert_eq!(says(&rt, "summary-security-title"), "Loading your security score");
    assert_eq!(says(&rt, "row-security-passkeys-value"), "Loading");
    assert_eq!(says(&rt, "row-security-two-factor-value"), "On");
    assert!(find(&rt, "group-security-todo").is_none(), "nothing is counted");
}

/// "Loading" is for what is not known: a part the source did read is drawn as read, whatever else is out.
#[test]
fn what_is_known_is_drawn_as_known_while_the_source_reads_again() {
    let rt = page_knowing(|all| SecurityFacts { reading: true, ..all }, false);
    assert_eq!(says(&rt, "summary-security-title"), "7 of 7 security steps done");
    assert_eq!(says(&rt, "row-security-password-desc"), "Changed 3 weeks ago");
    assert_eq!(says(&rt, "row-security-passkeys-value"), "2");
    assert!(!every_text(&rt).contains("Loading"));
}

/// The grid, measured on the built page (index.md "The grid"): every row's end stops at -16 of its card, a value in
/// front of an arrow at -32; the summary card is the column's full width; no row is taller than 52.
#[test]
fn every_row_ends_at_minus_16_and_the_summary_is_the_full_column() {
    let rt = runtime("DW-S01");
    let right = |key: &str| {
        let r = info(&rt, key).rect;
        r[0] + r[2]
    };
    let mut seen = 0;
    for (group, rows) in [
        ("sign-in", vec!["password", "two-factor", "passkeys"]),
        ("this-device", vec!["lock", "lock-after", "capture"]),
        ("devices", vec!["devices", "approve", "activity"]),
    ] {
        let card = right(&format!("group-security-{group}-card"));
        for row in rows {
            let key = format!("row-security-{row}");
            assert!(
                (right(&format!("{key}-end")) - (card - 16.0)).abs() < 0.6,
                "{key}: its end is at -16"
            );
            assert!(info(&rt, &key).rect[3] <= 52.0 + 0.1, "{key}: at most 52 high");
            seen += 1;
        }
    }
    assert_eq!(seen, 9);
    // A value in front of an arrow: 8 space and the arrow's 8, so the value ends at -32.
    let card = right("group-security-sign-in-card");
    assert!((right("row-security-two-factor-value") - (card - 32.0)).abs() < 0.6);
    let (column, summary) = (info(&rt, "set-col").rect, info(&rt, "summary-security").rect);
    assert!((column[2] - summary[2]).abs() < 0.6, "{column:?} {summary:?}");
    assert!(summary[2] <= 720.0 + 0.1);
}

/// Lock Beebeeb is ONE switch that is the row; turning it off takes the delay row away, on brings it back.
#[test]
fn the_lock_row_is_one_switch_and_the_delay_row_follows_it() {
    let mut rt = runtime("DW-S01");
    assert_eq!(info(&rt, "row-security-lock").role, "switch");
    assert!(find(&rt, "row-security-lock-after").is_some());
    assert_eq!(says(&rt, "row-security-lock-after-menu-label"), "5 min");
    click(&mut rt, "row-security-lock");
    assert!(says(&rt, "row-security-lock-desc").starts_with("Off: anyone using"));
    assert!(
        find(&rt, "row-security-lock-after").is_none(),
        "no delay while the lock is off"
    );
    click(&mut rt, "row-security-lock");
    assert!(find(&rt, "row-security-lock-after").is_some());
}

/// "Lock again after" opens the delay menu under its pop-up, right edges together; a choice is taken and the menu closes.
#[test]
fn the_delay_menu_opens_from_its_row_and_a_choice_is_taken() {
    let mut rt = runtime("DW-S01");
    click(&mut rt, "row-security-lock-after");
    assert!(matches!(rt.state.account.dialog, Some(Dialog::LockDelay(_))));
    let (menu, pop) = (info(&rt, "menu-0").rect, info(&rt, "row-security-lock-after-menu").rect);
    assert!(
        ((menu[0] + menu[2]) - (pop[0] + pop[2])).abs() < 1.5,
        "{menu:?} hangs from {pop:?}: right edges together"
    );
    key(&mut rt, Key::Down);
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.dialog, None);
    assert_eq!(says(&rt, "row-security-lock-after-menu-label"), "30 min");
}

/// Hide from screen capture is a switch that is the row and says what it does in either state.
#[test]
fn the_capture_row_is_a_switch() {
    let mut rt = runtime("DW-S01");
    assert_eq!(info(&rt, "row-security-capture").role, "switch");
    assert_eq!(
        says(&rt, "row-security-capture-title"),
        "Hide Beebeeb from screen capture"
    );
    click(&mut rt, "row-security-capture");
    assert!(says(&rt, "row-security-capture-desc").starts_with("Screenshots, recordings"));
}

/// A window too low for the lock delay's menu below its button (the VM's was about 790 pt high): the menu flips and sits
/// above the button, the same gap away, and never covers it.
#[test]
fn a_lock_menu_with_no_room_below_flips_above_its_button_and_never_covers_it() {
    let mut flipped = 0;
    for height in [638.0_f32, 700.0, 900.0] {
        let mut state = init();
        assert!(super::scene("A-security-lock-menu", &mut state));
        let mut rt = window(state);
        rt.set_viewport((958.0, height), 2.0);
        rt.frame(0.0);
        settle(&mut rt);
        let (button, menu) = (info(&rt, "row-security-lock-after-menu").rect, info(&rt, "menu-0").rect);
        let (b_top, b_bottom) = (button[1], button[1] + button[3]);
        let (m_top, m_bottom) = (menu[1], menu[1] + menu[3]);
        let gap = if m_top >= b_bottom {
            m_top - b_bottom
        } else {
            b_top - m_bottom
        };
        assert!(
            m_top >= b_bottom - 0.5 || m_bottom <= b_top + 0.5,
            "{height}: the menu covers its button {button:?} {menu:?}"
        );
        assert!(
            (gap - 5.0).abs() < 1.0,
            "{height}: {gap} pt between the button and the menu"
        );
        flipped += usize::from(m_bottom <= b_top + 0.5);
    }
    assert!(flipped >= 1, "the low windows flip the menu");
}

/// Every scene of the page draws: the states of the design (offline, loading, to do, unlocked, the lock's menu and
/// password step), each with what it must say and nothing it must not.
#[test]
fn the_scenes_of_the_page_say_their_state() {
    let scene = |name: &str| {
        let mut state = init();
        assert!(super::scene(name, &mut state), "{name}");
        let rt = window(state);
        super::security_overview::render_as_offline(false);
        rt
    };
    let rt = scene("A-security-offline");
    assert!(find(&rt, "notice-security-offline").is_some());
    assert_eq!(says(&rt, "row-security-password-value"), "Offline");
    assert_eq!(says(&rt, "row-security-activity-value"), "Offline");
    assert_eq!(says(&rt, "summary-security-title"), "Security score not known yet");
    assert!(find(&rt, "row-security-lock").is_some(), "what this PC knows stays");
    let rt = scene("A-security-loading");
    assert!(find(&rt, "skeleton").is_some());
    let rt = scene("A-security-todo");
    assert_eq!(says(&rt, "summary-security-title"), "6 of 7 security steps done");
    let rt = scene("A-security-unlocked");
    assert!(find(&rt, "row-security-lock-after").is_none());
    assert!(says(&rt, "row-security-capture-desc").starts_with("Screenshots"));
    let rt = scene("A-security-lock-menu");
    assert!(find(&rt, "menu-0").is_some());
    let mut rt = scene("A-security-lock-refused");
    assert_eq!(info(&rt, "row-security-lock-password").role, "button");
    assert_eq!(
        says(&rt, "row-security-lock-password-button-label"),
        "Use password\u{2026}"
    );
    click(&mut rt, "row-security-lock-password");
    assert_eq!(says(&rt, "dlg-title"), super::app_lock_password::TITLE);
    let rt = scene("A-security-lock-password");
    assert_eq!(says(&rt, "dlg-title"), super::app_lock_password::TITLE);
}

/// The "Delete your Beebeeb account" row follows where the deletion stands: no request opens DW-A58; a sent link
/// opens DW-A81 (Cancel), a scheduled deletion DW-A82 (Undo). Settings never loses the way to either.
#[test]
fn the_delete_row_opens_the_page_for_where_the_deletion_stands() {
    use super::source::Deletion;
    for (deletion, pane) in [
        (Deletion::None, Pane::Delete),
        (Deletion::LinkSent, Pane::DeleteLink),
        (
            Deletion::Scheduled {
                on: "5 December at 18:42".into(),
                store_renews: false,
            },
            Pane::DeleteScheduled,
        ),
    ] {
        let mut state = init();
        assert!(super::scene("DW-A51", &mut state));
        state.account.source = Some(Box::new(BoardAccount::new().with_deletion(deletion.clone())));
        let mut rt = window(state);
        tab_to(&mut rt, "row-account-delete");
        key(&mut rt, Key::Enter);
        assert_eq!(rt.state.account.pane, pane, "{deletion:?}");
    }
}

// ---- A frozen account ----

/// 0.8.25 named a frozen account; the native app read the profile's `frozen_at` and showed nothing, so what
/// Beebeeb refused had no reason. The Account page names it, on the shared notice line.
#[test]
fn a_frozen_account_is_named_on_the_account_page() {
    let page = |source: BoardAccount| {
        let mut state = init();
        assert!(super::scene("DW-A51", &mut state));
        state.account.source = Some(Box::new(source));
        window(state)
    };
    let frozen = page(BoardAccount::new().frozen_account());
    let text = every_text(&frozen);
    assert!(find(&frozen, "notice-account-frozen").is_some(), "{text}");
    assert!(
        text.contains(
            "This account is frozen, so uploads, sharing and permanent deletes are refused. Contact support@beebeeb.io."
        ),
        "{text}"
    );
    assert!(find(&page(BoardAccount::new()), "notice-account-frozen").is_none());
}
