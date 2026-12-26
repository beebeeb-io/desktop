//! Sign-in and security on the real engine against the parent module's fake: what the page is told
//! (`AccountSource::security_facts`), for which session and account, and when its count and its own reads are made
//! (the score, the password's last change and the passkeys: `account_security.rs`). Every name is invented.

use super::*;

/// What no read has answered yet: nothing is known, and nothing is a guess (app lock is read: `app_lock_tests`).
fn nothing_is_known_before_a_read(facts: &SecurityFacts) {
    assert!(facts.password_changed.is_none() && facts.backup_codes.is_none());
    assert!(facts.passkeys.is_none() && facts.activity.is_none() && facts.factors.is_none());
    assert!(!facts.can_sign_out_all, "Drive is the one app on this PC");
}

#[test]
fn the_security_page_says_what_beebeeb_answered_for_this_account_and_nothing_before_it_was_read() {
    let server = server();
    server.two_factor.lock().unwrap()[0] = Some(true);
    // An account with an authenticator, two passkeys and a confirmed master key, whose password has no day.
    server.security_says(0, SCORE_BODY_EVERYTHING, SECURITY_BODY_NO_DATE);
    let mut source = Source::new(signed_in(&server));
    // Before anything is read: nothing is known, and nothing is a guess.
    let before = source.security_facts();
    assert_eq!((before.two_factor, before.sessions), (None, Count::NotKnown));
    nothing_is_known_before_a_read(&before);
    assert!(!before.reading, "nothing is out before a pane opens");
    // The page never waits on a read (Sign out must work offline): drawn at once, every part "Not known".
    assert_eq!(source.pane_state(Pane::Security), PaneState::Ready);
    opened(&mut source, Pane::Security);
    assert_eq!(source.pane_state(Pane::Security), PaneState::Ready);
    let facts = source.security_facts();
    assert_eq!(facts.two_factor, Some(true));
    assert_eq!(facts.sessions, Count::Known(3), "one per session of the list");
    assert_eq!(facts.passkeys, Some(2));
    assert_eq!(facts.password_changed, None, "Beebeeb gave no day: none is made up");
    assert!(!facts.reading, "answered");
    assert_eq!(steps(&facts).len(), 5, "everything Beebeeb vouches for is counted");
    assert!(steps(&facts).iter().all(|(_, done)| *done));
    assert!(
        facts.activity.is_none() && !facts.can_sign_out_all,
        "never read here, never claimed"
    );
    // Off is said only when the profile says off.
    server.two_factor.lock().unwrap()[0] = Some(false);
    source.reload(Pane::Security);
    settle(&mut source);
    assert_eq!(
        source.security_facts().two_factor,
        Some(false),
        "the profile's mark wins for the row"
    );
}

/// The profile did not carry the mark: not known, never off, until Beebeeb's own Security read says it.
#[test]
fn a_profile_without_the_two_factor_mark_is_not_known_never_off_until_the_security_read_says_it() {
    let server = server();
    server.security_answers(SERVER_ERROR);
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Security);
    assert_eq!(source.pane_state(Pane::Security), PaneState::Ready);
    assert_eq!(
        source.security_facts().two_factor,
        None,
        "no profile mark, and no read said it"
    );
    server.security_answers(ANSWER);
    source.reload(Pane::Security);
    settle(&mut source);
    assert_eq!(
        source.security_facts().two_factor,
        Some(false),
        "Beebeeb's own Security read says it (an authenticator is off)"
    );
}

/// A list that was never read is "not known" (never 0). A re-read that fails over a list that was read keeps
/// that list's count, as Devices and sessions keeps its rows (no sign-out was sent since it was read).
#[test]
fn a_sessions_list_that_fails_is_never_counted_as_none() {
    let server = server();
    server.two_factor.lock().unwrap()[0] = Some(true);
    // The first read of the list fails: there is nothing to count.
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Account);
    server.read_mode.store(SERVER_ERROR, Ordering::SeqCst);
    source.opened(Pane::Security);
    settle(&mut source);
    let facts = source.security_facts();
    assert_eq!(facts.sessions, Count::NotKnown, "never 0 for a list that was not read");
    assert_eq!(source.pane_state(Pane::Security), PaneState::Ready, "the page stays up");
    // Reading the page again reads the list again too.
    server.read_mode.store(ANSWER, Ordering::SeqCst);
    source.reload(Pane::Security);
    settle(&mut source);
    assert_eq!(source.security_facts().sessions, Count::Known(3));
    assert_eq!(source.security_facts().two_factor, Some(true));
    // A later re-read that fails keeps what was read.
    server.read_mode.store(SERVER_ERROR, Ordering::SeqCst);
    source.reload(Pane::Sessions);
    settle(&mut source);
    assert_eq!(
        source.security_facts().sessions,
        Count::Known(3),
        "the list that was read stands"
    );
}

#[test]
fn signed_out_the_security_page_holds_nothing_before_any_poll() {
    let server = server();
    server.two_factor.lock().unwrap()[0] = Some(true);
    let engine = signed_in(&server);
    let mut source = Source::new(engine.clone());
    opened(&mut source, Pane::Security);
    assert_eq!(source.security_facts().two_factor, Some(true));
    assert!(source.security_facts().passkeys.is_some(), "read for this session");
    engine.sign_out_keeping_local_data().expect("signs out");
    // No poll ran: the accessor itself refuses what another session read.
    let facts = source.security_facts();
    assert_eq!((facts.two_factor, facts.sessions), (None, Count::NotKnown));
    assert!(
        facts.passkeys.is_none() && facts.password_changed.is_none() && facts.factors.is_none(),
        "nothing of the score, the password or the passkeys of a session that is over"
    );
    assert_eq!(source.pane_state(Pane::Security), PaneState::SignedOut);
}

#[test]
fn another_account_never_sees_the_first_ones_two_factor_device_count_or_security() {
    let server = server();
    *server.two_factor.lock().unwrap() = [Some(true), Some(false)];
    // The first account has two passkeys and a day; the second has none and no day.
    server.security_says(0, SCORE_BODY_EVERYTHING, SECURITY_BODY);
    let no_day =
        json!({ "password_changed_at": null, "two_factor": { "totp": false, "passkeys": 0 }, "sessions_count": 1 });
    server.security_says(1, SCORE_BODY, &no_day.to_string());
    let engine = signed_in(&server);
    let mut source = Source::new(engine.clone());
    opened(&mut source, Pane::Security);
    assert_eq!(source.security_facts().two_factor, Some(true));
    assert_eq!(source.security_facts().sessions, Count::Known(3));
    assert_eq!(source.security_facts().passkeys, Some(2));
    assert_eq!(
        source.security_facts().password_changed.as_deref(),
        Some("on 4 May 2026")
    );
    // The first account's answers are slow: they land after the second account signed in.
    server.read_delay_ms.store(400, Ordering::SeqCst);
    source.reload(Pane::Security);
    source.reload(Pane::Sessions);
    engine.sign_out_keeping_local_data().expect("signs out");
    sign_in(&engine, &server.people[1]);
    let facts = source.security_facts();
    assert_eq!(facts.two_factor, None, "before the poll: nothing of the first");
    assert!(
        !matches!(facts.sessions, Count::Known(_)),
        "before the poll: no count of the first"
    );
    assert!(
        facts.passkeys.is_none() && facts.password_changed.is_none() && facts.factors.is_none(),
        "before the poll: no passkey, day or step of the first"
    );
    server.read_delay_ms.store(0, Ordering::SeqCst);
    settle(&mut source);
    std::thread::sleep(Duration::from_millis(500));
    settle(&mut source);
    // The page is on screen: the second account's own values were read without a reopening.
    let facts = source.security_facts();
    assert_eq!(facts.two_factor, Some(false), "the second account's own mark");
    assert_eq!(facts.sessions, Count::Known(1), "the second account's own list");
    assert_eq!(facts.passkeys, Some(0), "the second account's own passkeys");
    assert_eq!(facts.password_changed, None, "the second account has no day");
    assert_eq!(
        steps(&facts),
        [
            (FactorKind::EmailVerified, true),
            (FactorKind::TwoFactor, false),
            (FactorKind::Passkeys, false)
        ],
        "the second account's own steps"
    );
}

/// The page does not wait for its count: what its own read said shows at once, and the count's row says it is
/// loading (never "Not known" for a list that is on its way, never the whole page on "Loading").
#[test]
fn the_security_page_shows_at_once_and_its_count_says_loading_until_it_answered() {
    let server = server();
    // Only the list is slow (the profile is the accounts' own route here, which does not wait).
    server.read_delay_ms.store(6_000, Ordering::SeqCst);
    let mut source = Source::new(signed_in(&server));
    source.opened(Pane::Security);
    let began = Instant::now();
    while source.pane_state(Pane::Security) != PaneState::Ready {
        assert!(began.elapsed() < Duration::from_secs(4), "the page waited for the list");
        source.pump();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        source.security_facts().sessions,
        Count::Reading,
        "the count's row says it is loading"
    );
    settle(&mut source);
    assert_eq!(source.security_facts().sessions, Count::Known(3));
    // Read again, slowly, with nothing in between: the count that is held stands while the new one is out.
    source.reload(Pane::Sessions);
    assert_eq!(source.security_facts().sessions, Count::Known(3));
    assert_eq!(source.pane_state(Pane::Security), PaneState::Ready);
    server.read_delay_ms.store(0, Ordering::SeqCst);
    settle(&mut source);
}

/// From the moment Beebeeb took a sign-out, the list read before it is not counted: the row says it is being
/// read again, for as long as that takes.
#[test]
fn a_count_is_never_of_a_list_read_before_a_sign_out_not_even_while_the_new_one_is_out() {
    let server = server();
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Sessions);
    opened(&mut source, Pane::Security);
    assert_eq!(source.security_facts().sessions, Count::Known(3));
    source.opened(Pane::Sessions);
    // The sign-out answers quickly; the list read after it is slow.
    server.read_delay_ms.store(6_000, Ordering::SeqCst);
    assert!(source.sign_out_device("s-phone"));
    source.opened(Pane::Security);
    let began = Instant::now();
    loop {
        source.pump();
        let taken = !server.deleted.lock().unwrap().is_empty();
        if taken && source.security_facts().sessions != Count::Known(3) {
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(4),
            "still counts the list read before the sign-out"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(source.security_facts().sessions, Count::Reading);
    server.read_delay_ms.store(0, Ordering::SeqCst);
    settle(&mut source);
    assert_eq!(source.security_facts().sessions, Count::Known(2));
}

/// A sign-out answered while the Security page shows: the page's count is of a list read AFTER that answer.
#[test]
fn a_sign_out_answered_under_the_security_page_is_followed_by_a_new_count() {
    let server = server();
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Sessions);
    server.change_delay_ms.store(300, Ordering::SeqCst);
    assert!(source.sign_out_device("s-phone"));
    // The person goes to Security before Beebeeb answered.
    source.opened(Pane::Security);
    settle(&mut source);
    assert_eq!(server.deleted.lock().unwrap().clone(), ["s-phone"]);
    assert_eq!(
        source.security_facts().sessions,
        Count::Known(2),
        "counted after the sign-out, not before"
    );
}

/// The same when a list read was already on its way: that list is older than the sign-out, so it is not counted,
/// and the list is read once more.
#[test]
fn a_list_read_before_a_sign_out_is_not_the_security_pages_count() {
    let server = server();
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Sessions);
    // A slow read of the list is under way at Beebeeb (it has taken its list) when the sign-out is sent.
    let (under_way, seen) = std::sync::mpsc::channel();
    *server.during_read.lock().unwrap() = Some(Box::new(move || {
        let _ = under_way.send(());
    }));
    server.read_delay_ms.store(6_000, Ordering::SeqCst);
    source.reload(Pane::Sessions);
    seen.recv_timeout(Duration::from_secs(60))
        .expect("the read reached Beebeeb");
    assert!(source.sign_out_device("s-phone"));
    source.opened(Pane::Security);
    // Beebeeb takes the sign-out while that read is still out.
    let began = Instant::now();
    while server.deleted.lock().unwrap().is_empty() {
        assert!(
            began.elapsed() < Duration::from_secs(4),
            "the sign-out waited for the read"
        );
        source.pump();
        std::thread::sleep(Duration::from_millis(10));
    }
    // (Only now: the slow read took its delay long ago; the read after it is quick.)
    server.read_delay_ms.store(0, Ordering::SeqCst);
    settle(&mut source);
    assert_eq!(server.deleted.lock().unwrap().clone(), ["s-phone"]);
    assert_eq!(
        source.security_facts().sessions,
        Count::Known(2),
        "the older list is not what is counted"
    );
}

/// A sign-out that was not done, said when Devices and sessions shows again: the list is read with it, even
/// when the Security page's count read it a moment ago.
#[test]
fn a_sign_out_said_later_reads_the_list_again_however_fresh() {
    let server = server();
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Sessions);
    server.change_mode.store(SERVER_ERROR, Ordering::SeqCst);
    server.change_delay_ms.store(300, Ordering::SeqCst);
    assert!(source.sign_out_device("s-phone"));
    // The person leaves; the answer lands under Security, whose count reads the list.
    opened(&mut source, Pane::Security);
    assert_eq!(source.notice(), None, "not said over another pane");
    let asked = server.asked("GET /api/v1/account/sessions");
    opened(&mut source, Pane::Sessions);
    assert!(
        source.notice().is_some() && source.notice_failed(),
        "said now, over its own pane"
    );
    assert_eq!(
        server.asked("GET /api/v1/account/sessions"),
        asked + 1,
        "read again with the words"
    );
}

#[test]
fn the_device_count_is_not_read_for_a_page_that_does_not_show_it() {
    let server = server();
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Account);
    assert_eq!(
        server.asked("GET /api/v1/account/sessions"),
        0,
        "Account does not count devices"
    );
    opened(&mut source, Pane::Security);
    assert_eq!(server.asked("GET /api/v1/account/sessions"), 1);
    // Fresh: opening it again asks nothing more.
    opened(&mut source, Pane::Security);
    assert_eq!(server.asked("GET /api/v1/account/sessions"), 1);
}

/// Offline (drive-complete-RC1 check 3): the page is drawn from what this PC holds, the parts Beebeeb would say are
/// "offline", and Sign out of Drive runs to the end. Its revoke is sent once and never answered, so the engine owes
/// it (LD-0028: recorded before it is sent; paid when the network is back, `app::session_revoke`).
#[test]
fn offline_the_security_page_shows_and_sign_out_runs_with_its_revoke_owed() {
    let server = server();
    server.two_factor.lock().unwrap()[0] = Some(true);
    let engine = signed_in(&server);
    let mut source = Source::new(engine.clone());
    server.offline.store(true, Ordering::SeqCst);
    opened(&mut source, Pane::Security);
    assert_eq!(
        source.pane_state(Pane::Security),
        PaneState::Ready,
        "the page, never \"Couldn't load this\""
    );
    assert!(source.offline(), "the reads found Beebeeb out of reach");
    let facts = source.security_facts();
    assert!(facts.can_sign_out, "Sign out of Drive is there offline");
    assert_eq!((facts.two_factor, facts.sessions), (None, Count::NotKnown));
    let logouts = || server.asked("POST /api/v1/auth/logout");
    let before = logouts();
    assert_eq!(source.sign_out_this_app(), SignOutAnswer::Pending);
    let began = Instant::now();
    let answer = loop {
        source.pump();
        if let Some(answer) = source.sign_out_result() {
            break answer;
        }
        assert!(began.elapsed() < Duration::from_secs(60), "the sign-out never answered offline");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(answer, SignOutAnswer::Done, "signed out offline");
    assert!(!engine.has_session());
    let began = Instant::now();
    while logouts() == before {
        assert!(began.elapsed() < Duration::from_secs(60), "the revoke was never tried");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(logouts(), before + 1, "one revoke, unanswered: owed");
    assert_eq!(source.pane_state(Pane::Security), PaneState::SignedOut);
    assert!(!source.offline(), "nothing is said of a session that is over");
}

// ---- The page's own read: the score, the password's last change and the passkeys (`account_security.rs`) ----

use crate::frames::account::source::FactorKind;

/// The score's steps as the page draws them: which, and whether each is done.
fn steps(facts: &SecurityFacts) -> Vec<(FactorKind, bool)> {
    facts
        .factors
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|f| (f.kind, f.done))
        .collect()
}

/// Settings > Security said "Security score not known yet", "Last change not known" and passkeys "Not known" for a
/// signed-in account while Beebeeb answered 200 to everything it was asked: the page never asked for the score
/// (`GET /account/security-score`) or the Security read (`GET /account/security`), the two routes that hold those
/// values. Both are asked when the page opens, once each, and what they answered is what the page says.
#[test]
fn the_security_page_asks_for_its_score_and_security_and_says_what_beebeeb_answered() {
    let server = server();
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Security);
    assert_eq!(server.asked("GET /api/v1/account/security-score"), 1, "the score is asked for");
    assert_eq!(server.asked("GET /api/v1/account/security"), 1, "the Security read is asked for");
    let facts = source.security_facts();
    // The fixtures' account: a verified mailbox, no authenticator, no passkey, a password set on 4 May 2026.
    assert_eq!(facts.passkeys, Some(0));
    assert_eq!(facts.password_changed.as_deref(), Some("on 4 May 2026"));
    assert_eq!(
        steps(&facts),
        [
            (FactorKind::EmailVerified, true),
            (FactorKind::TwoFactor, false),
            (FactorKind::Passkeys, false)
        ],
        "what Beebeeb can say yes or no to, and nothing it cannot say"
    );
    // Opening the page again reads it again: a change made on a page under it (a passkey, the password) shows.
    opened(&mut source, Pane::Security);
    assert_eq!(server.asked("GET /api/v1/account/security-score"), 2);
    assert_eq!(server.asked("GET /api/v1/account/security"), 2);
}

/// A read that failed is not "Not known" for good: the page says it could not read everything, with Try again, and
/// the button asks again. Beebeeb answering after that fills the page and the words go.
#[test]
fn a_security_read_that_failed_offers_try_again_and_the_answer_after_it_fills_the_page() {
    let server = server();
    server.security_answers(SERVER_ERROR);
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Security);
    let facts = source.security_facts();
    assert!(facts.factors.is_none() && facts.passkeys.is_none() && facts.password_changed.is_none());
    assert_eq!(source.pane_state(Pane::Security), PaneState::Ready, "the page stays up (Sign out is local)");
    assert_eq!(source.notice(), Some(NOT_ALL_READ), "said, not left as a silent \"Not known\"");
    assert!(source.notice_failed());
    assert_eq!(source.notice_action(), Some(TRY_AGAIN));
    // Beebeeb answers now: the button asks again.
    server.security_answers(ANSWER);
    source.run_notice_action();
    settle(&mut source);
    assert_eq!(source.notice(), None, "read: nothing is left to say");
    assert_eq!(source.security_facts().passkeys, Some(0));
    assert!(source.security_facts().factors.is_some());
    // And a page that failed reads again when it is opened again, without the button.
    server.security_answers(SERVER_ERROR);
    opened(&mut source, Pane::Account);
    opened(&mut source, Pane::Security);
    assert_eq!(source.notice(), Some(NOT_REFRESHED), "what was read stands, and it says it is not fresh");
    assert_eq!(source.security_facts().passkeys, Some(0), "what was read before stands");
    server.security_answers(ANSWER);
    opened(&mut source, Pane::Account);
    opened(&mut source, Pane::Security);
    assert_eq!(source.notice(), None);
}

/// The page does not wait for its own read: it is drawn at once and says the parts are being read (never "Not known"
/// for what is on its way, and nothing wrong is said yet); the answer fills it.
#[test]
fn the_security_page_says_it_is_reading_while_its_own_read_is_out() {
    let server = server();
    server.security_delay_ms.store(3_000, Ordering::SeqCst);
    let mut source = Source::new(signed_in(&server));
    source.opened(Pane::Security);
    assert_eq!(
        source.pane_state(Pane::Security),
        PaneState::Ready,
        "the page does not wait"
    );
    let facts = source.security_facts();
    assert!(facts.reading, "asked, not answered");
    assert!(facts.factors.is_none() && facts.passkeys.is_none() && facts.password_changed.is_none());
    assert_eq!(source.notice(), None, "nothing is wrong yet");
    server.security_delay_ms.store(0, Ordering::SeqCst);
    settle(&mut source);
    let facts = source.security_facts();
    assert!(!facts.reading, "answered");
    assert_eq!(facts.passkeys, Some(0));
    // A read that is out over values that are held: they stay drawn, and the page does not go back to loading them.
    server.security_delay_ms.store(3_000, Ordering::SeqCst);
    source.reload(Pane::Security);
    let facts = source.security_facts();
    assert!(
        facts.reading && facts.passkeys == Some(0),
        "what was read stands while it is read again"
    );
    server.security_delay_ms.store(0, Ordering::SeqCst);
    settle(&mut source);
}

/// One of the two answers failed: what the other said is said (the password's day and the passkeys come from the
/// Security read; with no score there is no step to count and no mailbox to call verified), and the rest is said to be
/// missing, with Try again.
#[test]
fn a_read_that_answers_in_part_says_what_it_has_and_that_the_rest_is_missing() {
    let server = server();
    server.score_mode.store(SERVER_ERROR, Ordering::SeqCst);
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Security);
    let facts = source.security_facts();
    assert_eq!(facts.password_changed.as_deref(), Some("on 4 May 2026"));
    assert_eq!(facts.passkeys, Some(0));
    assert_eq!(
        facts.two_factor,
        Some(false),
        "the profile did not say; the Security read does"
    );
    assert!(facts.factors.is_none(), "no score: nothing is counted as done or left");
    assert_eq!(source.notice(), Some(NOT_ALL_READ));
    assert_eq!(source.notice_action(), Some(TRY_AGAIN));
    server.score_mode.store(ANSWER, Ordering::SeqCst);
    source.run_notice_action();
    settle(&mut source);
    assert!(source.security_facts().factors.is_some());
    assert_eq!(source.notice(), None);
}

/// Asked for the Security page only, and only for a session that is open: no other pane reads it, nothing is asked
/// signed out, and a session that signs in under the page is read once without a reopening.
#[test]
fn the_security_reads_are_for_the_security_page_and_for_a_session_that_is_open() {
    let server = server();
    let engine = engine_on(&server);
    let mut source = Source::new(engine.clone());
    opened(&mut source, Pane::Security);
    assert_eq!(
        server.asked("GET /api/v1/account/security-score"),
        0,
        "signed out: nothing is asked"
    );
    sign_in(&engine, &server.people[0]);
    assert!(source.pump().changed, "the page that shows reads for the new session");
    settle(&mut source);
    assert_eq!(server.asked("GET /api/v1/account/security-score"), 1);
    assert_eq!(server.asked("GET /api/v1/account/security"), 1);
    assert_eq!(source.security_facts().passkeys, Some(0));
    // No other pane asks for them.
    for pane in [
        Pane::Account,
        Pane::Sessions,
        Pane::Passkeys,
        Pane::TwoFactor,
        Pane::Password,
    ] {
        opened(&mut source, pane);
    }
    assert_eq!(server.asked("GET /api/v1/account/security-score"), 1);
    assert_eq!(server.asked("GET /api/v1/account/security"), 1);
    // The page closed: a new session is not read for it.
    source.closed();
    engine.sign_out_keeping_local_data().expect("signs out");
    sign_in(&engine, &server.people[0]);
    source.pump();
    settle(&mut source);
    assert_eq!(
        server.asked("GET /api/v1/account/security-score"),
        1,
        "no pane shows it"
    );
    assert!(
        source.security_facts().passkeys.is_none(),
        "and nothing of the earlier session is held"
    );
}

/// A worker that never answers does not leave the page on "loading": past the bound the read counts as failed, the
/// page says so with Try again, and an answer that does come later is still taken in.
#[test]
fn a_read_that_is_out_too_long_is_a_failed_read_not_a_page_left_loading() {
    let server = server();
    server.security_delay_ms.store(4_000, Ordering::SeqCst);
    let mut source = Source::new(signed_in(&server));
    source.opened(Pane::Security);
    assert!(source.security_facts().reading);
    source.security.out_for_too_long();
    source.pump();
    let facts = source.security_facts();
    assert!(!facts.reading, "given up on: not loading for good");
    assert_eq!(source.notice(), Some(NOT_ALL_READ));
    assert_eq!(source.notice_action(), Some(TRY_AGAIN));
    assert!(
        source.offline(),
        "a read that never answered reads as Beebeeb out of reach"
    );
    // The late answer is taken in when it comes, and the words go.
    server.security_delay_ms.store(0, Ordering::SeqCst);
    let began = Instant::now();
    while source.security_facts().passkeys.is_none() {
        source.pump();
        assert!(began.elapsed() < Duration::from_secs(60), "the late answer was lost");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(source.security_facts().passkeys, Some(0));
}

/// A read the lock cut short, or a locked screen: no call could be made, so nothing was asked of Beebeeb and nothing is
/// said; the page is read again once a call can be made. Never "Couldn't read everything" for a lock.
#[test]
fn a_locked_screen_is_not_a_failed_read_and_the_page_is_read_when_it_opens_again() {
    let server = server();
    let engine = signed_in(&server);
    let mut source = Source::new(engine.clone());
    opened(&mut source, Pane::Security);
    let asked = || server.asked("GET /api/v1/account/security-score");
    assert_eq!(asked(), 1);
    // A read that found no session to ask under (the lock landed on it): nothing is said, and it is asked again once.
    source.security.answer_for_test(Err(AccountCallError::NotSignedIn));
    source.pump();
    settle(&mut source);
    assert_eq!(source.notice(), None, "nothing was asked of Beebeeb: nothing to say");
    assert_eq!(asked(), 2, "asked again, once, without a reopening");
    assert_eq!(source.security_facts().passkeys, Some(0));
    // Under a locked screen nothing is asked and nothing is said, whatever cut a read short.
    let _ = engine.lock_screen();
    source.security.answer_for_test(Err(AccountCallError::NotSignedIn));
    for _ in 0..3 {
        source.pump();
    }
    settle(&mut source);
    assert_eq!(
        (asked(), source.notice()),
        (2, None),
        "locked: nothing is asked, nothing is said"
    );
    // The screen opens: the page is read once.
    engine
        .unlock_screen_platform_verified(engine.session_turn())
        .expect("the screen opens");
    source.pump();
    settle(&mut source);
    assert_eq!(asked(), 3, "read once when a call can be made");
    assert_eq!(source.notice(), None);
    assert_eq!(source.security_facts().passkeys, Some(0));
}
