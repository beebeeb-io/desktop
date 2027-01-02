//! The account sections in the running app's window, on the real engine against the parent module's fake: what
//! is drawn, pressed and said. Every name is invented.

use rune::{Env, Runtime, Tx};

use super::*;
use crate::shell::app::{Event as ShellEvent, SettingsPane};
use crate::shell::host;
use crate::State;

fn window_on(engine: TestEngine, section: SettingsPane) -> Runtime<State> {
    let state = crate::shell::state::init_on_engine(crate::shell::host::Shell::fixture(), engine);
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, crate::view, (958.0, 638.0), env);
    rt.on_key = Some(host::on_key);
    rt.poll = Some(|s: &mut State, _: f64, tx: &mut Tx| crate::frames::account::poll(s, tx));
    rt.frame(0.0);
    rt.update(move |s, _| {
        host::dispatch(s, ShellEvent::OpenSettings(section));
    });
    rt.frame(0.016);
    rt
}

fn says_anywhere(rt: &Runtime<State>, words: &str) -> bool {
    rt.elements().iter().any(|e| {
        e.text.as_deref().is_some_and(|t| t.contains(words)) || e.label.as_deref().is_some_and(|l| l.contains(words))
    })
}

/// What the element keyed `key` says ("" when there is none).
fn text(rt: &Runtime<State>, key: &str) -> String {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .and_then(|e| e.text)
        .unwrap_or_default()
}

/// What the element keyed `key` is named.
fn label(rt: &Runtime<State>, key: &str) -> String {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .and_then(|e| e.label)
        .unwrap_or_default()
}

/// The pane's toast (`toast`) says these words.
fn toast_says(rt: &Runtime<State>, words: &str) -> bool {
    label(rt, "toast").contains(words)
}

/// The Account page has read the account: the email row says whose it is.
fn account_loaded(rt: &Runtime<State>) -> bool {
    // The address stands there while the page is still read: the plan's line comes with the answer.
    text(rt, "row-account-email-value") == FIRST && has(rt, "summary-account-plan-title")
}

/// A device row (`dev-<n>`, its `-title`) is drawn for this device name.
fn device(rt: &Runtime<State>, who: &str) -> bool {
    rt.elements().iter().any(|e| {
        !e.exiting
            && e.text.as_deref() == Some(who)
            && e.key.as_deref().is_some_and(|k| {
                k.strip_prefix("dev-")
                    .and_then(|k| k.strip_suffix("-title"))
                    .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            })
    })
}

fn has(rt: &Runtime<State>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some(key))
}

/// The pane's toast is drawn as a failure: it is read at once (role "alert"; a Settings toast's mark is ink in both, the
/// words say what failed).
fn toast_is_failure(rt: &Runtime<State>) -> bool {
    rt.elements()
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some("toast") && e.role == "alert")
}

fn wait_for(rt: &mut Runtime<State>, what: &str, done: impl Fn(&Runtime<State>) -> bool) {
    let began = Instant::now();
    while !done(rt) {
        assert!(began.elapsed() < Duration::from_secs(10), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
        rt.frame(0.1);
    }
}

/// [`wait_for`], for something that takes a toast's whole time.
fn wait_long_for(rt: &mut Runtime<State>, what: &str, done: impl Fn(&Runtime<State>) -> bool) {
    let began = Instant::now();
    while !done(rt) {
        assert!(
            began.elapsed() < STAYS_FAILED + Duration::from_secs(10),
            "never: {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
        rt.frame(0.1);
    }
}

/// Opens a row of a page the way a person does when it is below the window's edge: Tab to it, Enter.
fn open_row(rt: &mut Runtime<State>, target: &str) {
    for _ in 0..80 {
        if rt
            .elements()
            .iter()
            .any(|e| !e.exiting && e.focused && e.key.as_deref() == Some(target))
        {
            rt.key(rune::KeyEvent {
                key: rune::Key::Enter,
                mods: rune::Mods::default(),
            });
            rt.frame(0.016);
            rt.frame(0.4);
            return;
        }
        rt.key(rune::KeyEvent {
            key: rune::Key::Tab,
            mods: rune::Mods::default(),
        });
        rt.frame(0.016);
    }
    panic!("Tab never reaches {target}");
}

fn click(rt: &mut Runtime<State>, key: &str) {
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no element keyed {key}"))
        .rect;
    let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    rt.frame(0.4);
}

#[test]
fn the_running_apps_account_draws_loading_then_the_account_and_never_a_sample() {
    let server = server();
    server.read_delay_ms.store(0, Ordering::SeqCst);
    let mut rt = window_on(signed_in(&server), SettingsPane::Account);
    wait_for(&mut rt, "the account", account_loaded);
    assert_eq!(text(&rt, "row-account-name-value"), FIRST_NAME);
    assert!(text(&rt, "summary-account-plan-line").contains("240 GB"));
    assert!(!has(&rt, "not-built"));
    for sample in ["Anna", "northwind", "Pass", "VPN", "Chat", "Mail"] {
        assert!(!says_anywhere(&rt, sample), "a sample value shows: {sample}");
    }
}

/// Sign-in and security in the running app: the page with what Beebeeb said for THIS account (two-factor, the
/// number of devices, the score's steps, the password's day and the passkeys), and for everything else "not known"
/// or "not available yet": no mark and no count from a value that was not read, no sample value, and nothing to
/// press that is not bound.
#[test]
fn the_running_apps_security_page_says_what_is_known_and_guesses_nothing() {
    let server = server();
    server.two_factor.lock().unwrap()[0] = Some(true);
    // An account with an authenticator, two passkeys and a master key Beebeeb vouches for; its password has a day.
    let security = json!({
        "password_changed_at": "2026-05-04T10:00:00+00:00",
        "two_factor": { "totp": true, "passkeys": 2 },
        "sessions_count": 3,
    });
    server.security_says(0, SCORE_BODY_EVERYTHING, &security.to_string());
    // App lock on (off until the person turns it on, win-22): the page then says how it opens and offers the delay.
    let engine = signed_in(&server);
    engine.set_app_lock_for(engine.session_turn(), true, None).unwrap();
    let mut rt = window_on(engine, SettingsPane::Security);
    let text = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
            .unwrap_or_default()
    };
    // The device count, two-factor and the page's own read are separate reads, each drawn when it lands (the page
    // never waits on a read): the test waits on all of them, not on the count alone (that raced the account read:
    // RC5-3).
    wait_for(&mut rt, "the page", |rt| {
        text(rt, "row-security-devices-value") == "3 signed in"
            && text(rt, "row-security-two-factor-value") == "On"
            && text(rt, "row-security-passkeys-value") == "2"
    });
    assert!(!has(&rt, "not-built"));
    // What Beebeeb said: the five steps it answered for, all done; the day of the password; the passkeys.
    assert_eq!(text(&rt, "summary-security-title"), "5 of 5 security steps done");
    assert_eq!(text(&rt, "row-security-password-desc"), "Changed on 4 May 2026");
    assert_ne!(text(&rt, "summary-security-title"), "Security score not known yet");
    assert!(!says_anywhere(&rt, "Last change not known"));
    // A state that was read is said in words (no marks): two-factor is On, the passkeys are counted.
    assert_eq!(text(&rt, "row-security-two-factor-title"), "Two-factor authentication");
    for sample in [
        "Anna",
        "northwind",
        "3 weeks",
        "backup codes",
        " of 3",
        &beebeeb_engine::os_words::for_this_os("anyone using this PC"),
    ] {
        assert!(!says_anywhere(&rt, sample), "a sample or a guess shows: {sample}");
    }
    // Nothing that is not bound can be pressed. App lock's switch and its delay are bound: drawn only once the engine
    // answered for this session (the row says "Not known yet" before; `app_lock_tests` pins that at the source), so
    // the test waits on that answer, then reads the engine's values (on, and the delay with nothing stored: five
    // minutes, decision 2519), never a sample's.
    wait_for(&mut rt, "app lock's answer", |rt| has(rt, "row-security-lock"));
    assert_eq!(
        text(&rt, "row-security-lock-desc"),
        beebeeb_engine::os_words::for_this_os("Opens with Windows Hello")
    );
    assert!(!says_anywhere(
        &rt,
        &beebeeb_engine::os_words::for_this_os("anyone using this PC")
    ));
    assert!(
        has(&rt, "row-security-lock-after"),
        "the time choice: the away lock acts on it"
    );
    assert_eq!(
        text(&rt, "row-security-lock-after-menu-label"),
        "5 min",
        "the pop-up says the engine's delay"
    );
    // Devices and sessions is bound: its row opens it.
    open_row(&mut rt, "row-security-devices");
    wait_for(&mut rt, "the sessions", |rt| device(rt, PHONE));
}

/// The page's own read failed, in the running window: the page says it could not read everything, with Try again
/// (the failure toast and its button), the score stays "not known", and the button asks again and fills the page.
/// "Not known" never stands with no way out.
#[test]
fn the_running_apps_security_page_says_it_could_not_read_and_try_again_fills_it() {
    let server = server();
    server.security_answers(SERVER_ERROR);
    let mut rt = window_on(signed_in(&server), SettingsPane::Security);
    wait_for(&mut rt, "the words and the button", |rt| {
        toast_says(rt, "Couldn't read everything. Some of this is missing.") && has(rt, "toast-action")
    });
    assert!(
        label(&rt, "toast-action").contains(TRY_AGAIN) && toast_is_failure(&rt),
        "said as a failure, with the button"
    );
    assert_eq!(
        text(&rt, "summary-security-title"),
        "Security score not known yet",
        "no score from a read that failed"
    );
    assert!(!has(&rt, "group-security-todo"), "nothing counted as left to do");
    // Beebeeb answers now: the button asks again, and the page says what it answered.
    server.security_answers(ANSWER);
    click(&mut rt, "toast-action");
    wait_for(&mut rt, "the page, read", |rt| text(rt, "summary-security-title").ends_with("security steps done"));
    assert_eq!(text(&rt, "summary-security-title"), "1 of 3 security steps done");
    assert!(!says_anywhere(&rt, "Couldn't read everything") && !has(&rt, "toast-action"));
    assert_eq!(text(&rt, "row-security-password-desc"), "Changed on 4 May 2026");
    assert_eq!(text(&rt, "row-security-passkeys-value"), "None");
    assert!(has(&rt, "row-security-todo-two-factor"), "what is left to do");
    // The second factor can be added here. A passkey can only where this PC has the system's passkey dialog
    // (Windows): only a step with an action is a to-do row, so on a Mac there is no passkey row at all.
    assert!(has(&rt, "row-security-todo-two-factor-btn"));
    let can_add = rt
        .state
        .account
        .source
        .as_ref()
        .is_some_and(|source| source.can_add_passkey());
    assert_eq!(
        has(&rt, "row-security-todo-passkeys"),
        can_add,
        "the passkey's row is for a PC that can add one"
    );
    assert_eq!(has(&rt, "row-security-todo-passkeys-btn"), can_add);
    if cfg!(target_os = "macos") {
        assert!(!can_add, "a Mac has no passkey dialog");
    }
}

#[test]
fn the_security_page_drops_the_first_account_when_another_signs_in() {
    let server = server();
    *server.two_factor.lock().unwrap() = [Some(true), Some(false)];
    let engine = signed_in(&server);
    let mut rt = window_on(engine.clone(), SettingsPane::Security);
    wait_for(&mut rt, "the page", |rt| {
        text(rt, "row-security-devices-value") == "3 signed in"
    });
    engine.sign_out_keeping_local_data().expect("signs out");
    // Before any poll of the source: a draw alone shows nothing of the account.
    rt.poll = None;
    rt.update(|_, _| {});
    rt.frame(0.016);
    rt.frame(1.0);
    assert_eq!(text(&rt, "account-state-title"), "Not signed in");
    assert!(!says_anywhere(&rt, "3 signed in"));
    sign_in(&engine, &server.people[1]);
    rt.poll = Some(|s: &mut State, _: f64, tx: &mut Tx| crate::frames::account::poll(s, tx));
    wait_for(&mut rt, "the second account's page", |rt| {
        text(rt, "row-security-devices-value") == "1 signed in"
    });
    // Two-factor has its own read after the sign-in: wait for it, as for the first account.
    wait_for(&mut rt, "the second account's two-factor read", |rt| {
        label(rt, "row-security-two-factor").contains("Your password alone signs you in")
    });
    assert!(!says_anywhere(&rt, "3 signed in"));
}

/// The name and the email rows of the live Account pane: the pages behind them answer, so both are links, and
/// no route ends on the full-window "not built yet" frame (which has no way back to Account).
#[test]
fn the_name_and_the_email_rows_are_links_now_their_pages_answer() {
    let server = server();
    let mut rt = window_on(signed_in(&server), SettingsPane::Account);
    wait_for(&mut rt, "the account", account_loaded);
    let role = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("no row keyed {key}"))
            .role
    };
    // The Name page and the email page answer: both rows are links, and say what they hold.
    assert_eq!(role(&rt, "row-account-name"), "link");
    assert_eq!(text(&rt, "row-account-name-value"), FIRST_NAME);
    assert_eq!(role(&rt, "row-account-email"), "link");
    assert_eq!(text(&rt, "row-account-email-value"), FIRST);
    assert!(!has(&rt, "not-built"));
}
/// Going from Account to Security and back never ends on the shell's frame: only a section nothing answers for
/// is. (Deleting the account's pages, DW-A58 and DW-A80 to DW-A83, answer since slice A6: their own tests are in
/// `account_deletion_tests.rs`.)
#[test]
fn no_route_from_a_live_pane_ends_on_the_not_built_frame() {
    let server = server();
    let mut rt = window_on(signed_in(&server), SettingsPane::Account);
    wait_for(&mut rt, "the account", account_loaded);
    // Security itself answers: its page, inside settings, with the sidebar.
    rt.update(|s, _| crate::frames::account::go(s, "DW-A52"));
    wait_for(&mut rt, "the Security page", |rt| has(rt, "summary-security"));
    // (Each page has a scroller of its own, so the page that was left leaves the tree over a frame or two.)
    rt.frame(0.016);
    rt.frame(0.4);
    assert!(!has(&rt, "not-built"));
    assert!(
        has(&rt, "Back to Drive-row") && has(&rt, "settings-search"),
        "the settings sidebar"
    );
    // (The sidebar's account head names the person, so the email is no sign of the Account page any more.)
    assert!(!says_anywhere(&rt, "deletion"));
    rt.update(|s, _| crate::frames::account::go(s, "DW-A51"));
    wait_for(&mut rt, "back on Account", |rt| {
        account_loaded(rt) && !has(rt, "not-built")
    });
}

/// A plan that was cancelled: the card says when it ends, and nowhere "renews".
#[test]
fn a_cancelled_plan_is_drawn_as_ending_not_as_renewing() {
    let server = server();
    *server.plan_status.lock().unwrap() = "cancelling";
    let mut rt = window_on(signed_in(&server), SettingsPane::Account);
    wait_for(&mut rt, "the account", account_loaded);
    assert!(text(&rt, "summary-account-plan-line").contains("cancels on 14 Mar 2099"));
    rt.update(|s, _| crate::frames::account::go(s, "DW-0708"));
    rt.frame(0.016);
    rt.frame(0.4);
    assert!(!has(&rt, "dlg"), "the plan has no dialog; the card says it (ACC-05)");
    assert!(text(&rt, "summary-account-plan-line").contains("cancels on"));
    for words in ["renews", "Renews"] {
        assert!(!says_anywhere(&rt, words), "{words}");
    }
}

/// Leaving the account panes tells the source: a new session is then not read for a pane nobody looks at.
#[test]
fn the_window_tells_the_source_when_no_account_pane_shows() {
    let server = server();
    let engine = signed_in(&server);
    let mut rt = window_on(engine.clone(), SettingsPane::Account);
    wait_for(&mut rt, "the account", account_loaded);
    assert_eq!(server.asked("GET /api/v1/me/profile"), 1);
    rt.update(|s, _| {
        host::dispatch(s, ShellEvent::Escape);
    });
    rt.frame(0.016);
    rt.frame(0.4);
    rt.update(|s, _| assert!(matches!(s.shell.app.screen(), crate::shell::app::Screen::Drive(_))));
    engine.lock();
    engine
        .unlock_with_phrase(Zeroizing::new(server.people[0].phrase.clone()))
        .expect("the phrase unlocks");
    for _ in 0..10 {
        rt.frame(0.1);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        server.asked("GET /api/v1/me/profile"),
        1,
        "back in Drive: nothing is asked"
    );
}

#[test]
fn the_window_drops_the_first_account_when_another_signs_in() {
    let server = server();
    let engine = signed_in(&server);
    let mut rt = window_on(engine.clone(), SettingsPane::DevicesAndSessions);
    wait_for(&mut rt, "the sessions", |rt| device(rt, PHONE));
    engine.sign_out_keeping_local_data().expect("signs out");
    // Before any poll of the source: a draw alone shows nothing of the account.
    rt.poll = None;
    rt.update(|_, _| {});
    rt.frame(0.016);
    rt.frame(1.0);
    for words in [PHONE, BROWSER, THIS_PC, FIRST, FIRST_NAME] {
        assert!(!says_anywhere(&rt, words), "signed out, still shows {words}");
    }
    assert_eq!(text(&rt, "account-state-title"), "Not signed in");
    sign_in(&engine, &server.people[1]);
    rt.poll = Some(|s: &mut State, _: f64, tx: &mut Tx| crate::frames::account::poll(s, tx));
    wait_for(&mut rt, "the second account's list", |rt| {
        text(rt, "dev-this-title") == "Another invented PC"
    });
    for words in [PHONE, BROWSER, THIS_PC, FIRST, FIRST_NAME] {
        assert!(!says_anywhere(&rt, words), "the second account sees {words}");
    }
}

#[test]
fn a_sign_out_in_the_window_is_confirmed_sent_once_and_said() {
    let server = server();
    let mut rt = window_on(signed_in(&server), SettingsPane::DevicesAndSessions);
    wait_for(&mut rt, "the sessions", |rt| device(rt, PHONE));
    // The first row is its own button: nothing is sent before the confirm.
    click(&mut rt, "dev-0");
    assert_eq!(
        text(&rt, "dlg-title"),
        format!("Sign out {PHONE}?"),
        "the confirm (DW-A56)"
    );
    assert!(server.deleted.lock().unwrap().is_empty());
    // The confirm's own button.
    click(&mut rt, "btn-0");
    wait_for(&mut rt, "the toast", |rt| toast_says(rt, SIGNED_OUT));
    assert!(
        has(&rt, "toast") && !has(&rt, "toast-0"),
        "something that worked: the pane's toast, not the settings one"
    );
    assert_eq!(server.deleted.lock().unwrap().clone(), ["s-phone"]);
    wait_for(&mut rt, "the row goes", |rt| !device(rt, PHONE));
    assert!(device(&rt, BROWSER));
    // The toast goes by itself after its time.
    wait_long_for(&mut rt, "the toast fades", |rt| {
        !toast_says(rt, SIGNED_OUT) && !has(rt, "toast")
    });

    // A sign-out Beebeeb did not take is drawn with a way to send it again, and the row stands.
    server.change_mode.store(SERVER_ERROR, Ordering::SeqCst);
    click(&mut rt, "dev-0");
    click(&mut rt, "btn-0");
    wait_for(&mut rt, "the refusal", |rt| toast_says(rt, NOT_SIGNED_OUT));
    assert!(device(&rt, BROWSER));
    assert!(label(&rt, "toast-action").contains(TRY_AGAIN));
    assert!(
        toast_is_failure(&rt),
        "something that was not done is drawn as a failure"
    );
    assert_eq!(server.deleted.lock().unwrap().clone(), ["s-phone", "s-web"]);
    // "Try again" sends it once more; it still fails, and the toast still offers it (the list read after the
    // answer shows the answer was taken in).
    let lists = server.asked("GET /api/v1/account/sessions");
    click(&mut rt, "toast-action");
    wait_for(&mut rt, "sent again, and the list read after it", |_| {
        server.deleted.lock().unwrap().len() == 3 && server.asked("GET /api/v1/account/sessions") > lists
    });
    wait_for(&mut rt, "the refusal again", |rt| {
        toast_says(rt, NOT_SIGNED_OUT) && has(rt, "toast-action")
    });
    assert_eq!(server.deleted.lock().unwrap().clone(), ["s-phone", "s-web", "s-web"]);
    // The toast goes when the pane is left.
    rt.update(|s, _| crate::frames::account::go(s, "DW-A51"));
    wait_for(&mut rt, "the account", account_loaded);
    // (It leaves with the toast's own fade: gone once that has run.)
    wait_for(&mut rt, "the toast is gone", |rt| !says_anywhere(rt, NOT_SIGNED_OUT));
    assert!(!has(&rt, "toast-action"));
}

#[test]
fn a_failed_read_is_drawn_with_a_way_to_try_again() {
    let server = server();
    let engine = signed_in(&server);
    server.read_mode.store(SERVER_ERROR, Ordering::SeqCst);
    let mut rt = window_on(engine, SettingsPane::DevicesAndSessions);
    wait_for(&mut rt, "the failure", |rt| has(rt, "dev-failed"));
    assert!(!device(&rt, PHONE));
    server.read_mode.store(ANSWER, Ordering::SeqCst);
    click(&mut rt, "dev-failed");
    wait_for(&mut rt, "the sessions", |rt| device(rt, PHONE));
    assert!(!has(&rt, "dev-failed"));
}

/// Something that was not done is drawn as a failure also when there is nothing to try again: a second press
/// while the first sign-out is on its way.
#[test]
fn a_refusal_with_nothing_to_try_again_is_still_drawn_as_a_failure() {
    let server = server();
    let mut rt = window_on(signed_in(&server), SettingsPane::DevicesAndSessions);
    wait_for(&mut rt, "the sessions", |rt| device(rt, PHONE));
    server.change_delay_ms.store(1_500, Ordering::SeqCst);
    for _ in 0..2 {
        click(&mut rt, "dev-0");
        click(&mut rt, "btn-0");
    }
    assert!(toast_says(&rt, STILL_SIGNING_OUT));
    assert!(toast_is_failure(&rt), "drawn as a failure");
    assert!(!has(&rt, "toast-action") && !has(&rt, "toast-0"));
    wait_for(&mut rt, "the sign-out lands", |rt| toast_says(rt, SIGNED_OUT));
    assert_eq!(server.deleted.lock().unwrap().clone(), ["s-phone"], "sent once");
}

/// An `active` plan Beebeeb says nothing is charged for: the card says what is used, and nowhere "renews".
#[test]
fn a_plan_nothing_is_charged_for_is_not_drawn_as_renewing() {
    for mock in [Some(true), None] {
        let server = server();
        *server.plan_mock.lock().unwrap() = mock;
        let mut rt = window_on(signed_in(&server), SettingsPane::Account);
        wait_for(&mut rt, "the account", account_loaded);
        assert!(
            text(&rt, "summary-account-plan-title").contains("Beebeeb plan"),
            "{mock:?}: the card is drawn"
        );
        for words in ["renews", "Renews", "2099"] {
            assert!(!says_anywhere(&rt, words), "{mock:?}: {words}");
        }
    }
    // The control: a plan that is charged again says so.
    let server = server();
    let mut rt = window_on(signed_in(&server), SettingsPane::Account);
    wait_for(&mut rt, "the account", account_loaded);
    assert!(text(&rt, "summary-account-plan-line").contains("renews 14 Mar 2099"));
}

/// An outage: the sign-out is refused and the list cannot be read again. The rows that were drawn stay, the
/// toast's Try again still sends; the toast goes by itself after its time, and then the pane says what it draws
/// could not be refreshed, with a Try again that reads.
#[test]
fn in_an_outage_the_list_stays_try_again_works_and_the_pane_says_it_could_not_refresh() {
    let server = server();
    let mut rt = window_on(signed_in(&server), SettingsPane::DevicesAndSessions);
    wait_for(&mut rt, "the sessions", |rt| device(rt, PHONE));
    server.change_mode.store(SERVER_ERROR, Ordering::SeqCst);
    server.read_mode.store(SERVER_ERROR, Ordering::SeqCst);
    let lists = server.asked("GET /api/v1/account/sessions");
    click(&mut rt, "dev-0");
    click(&mut rt, "btn-0");
    wait_for(&mut rt, "the refusal, and the list read after it", |rt| {
        toast_says(rt, NOT_SIGNED_OUT) && server.asked("GET /api/v1/account/sessions") > lists
    });
    rt.frame(0.1);
    assert!(
        device(&rt, PHONE) && device(&rt, BROWSER),
        "the rows that were drawn stay"
    );
    assert!(!has(&rt, "dev-failed"));
    // Try again still sends that sign-out.
    click(&mut rt, "toast-action");
    wait_for(&mut rt, "sent again", |_| server.deleted.lock().unwrap().len() == 2);
    assert_eq!(server.deleted.lock().unwrap().clone(), ["s-phone", "s-phone"]);
    wait_for(&mut rt, "the refusal again", |rt| {
        toast_says(rt, NOT_SIGNED_OUT) && has(rt, "toast-action")
    });
    // The toast goes by itself. What is left is the pane's word about what it draws.
    wait_long_for(&mut rt, "the toast has had its time", |rt| {
        !toast_says(rt, NOT_SIGNED_OUT) && toast_says(rt, NOT_REFRESHED)
    });
    assert!(has(&rt, "toast-action") && device(&rt, PHONE));
    assert_eq!(server.deleted.lock().unwrap().len(), 2, "nothing more was sent");
    // Its Try again reads; Beebeeb answers; nothing is said any more.
    server.change_mode.store(ANSWER, Ordering::SeqCst);
    server.read_mode.store(ANSWER, Ordering::SeqCst);
    click(&mut rt, "toast-action");
    wait_for(&mut rt, "read again", |rt| {
        !toast_says(rt, NOT_REFRESHED) && !has(rt, "toast-action")
    });
    assert_eq!(server.deleted.lock().unwrap().len(), 2, "a read, not a sign-out");
    assert!(device(&rt, PHONE));
}

// ---- The window ----------------------------------------------------------------------------------------------

#[test]
fn the_running_app_signs_out_of_drive_from_its_confirm_and_has_no_all_apps_row() {
    let server = super::bound::bound();
    let engine = server.signed_in();
    let mut rt = window_on(engine.clone(), SettingsPane::Security);
    wait_for(&mut rt, "the page", |rt| has(rt, "group-security-devices"));
    // The sign-out rows are Account's: Drive is the one app on this PC, so there is no all-apps row.
    rt.update(|s, _| crate::frames::account::go(s, "DW-A51"));
    wait_for(&mut rt, "the account", |rt| has(rt, "row-account-sign-out"));
    assert!(!has(&rt, "row-account-sign-out-all"), "Drive is the one app on this PC");
    open_row(&mut rt, "row-account-sign-out");
    assert!(has(&rt, "dlg"), "the confirm opens");
    click(&mut rt, "btn-1");
    wait_for(&mut rt, "the sign-out", |_| !engine.has_session());
}

/// Offline (drive-complete-RC1 check 3): Settings > Sign-in and security shows the page with what Beebeeb says
/// marked "Offline", never "Couldn't load this", and Sign out of Drive signs out from its confirm.
#[test]
fn offline_the_running_app_shows_the_security_page_and_can_sign_out_of_drive() {
    let server = server();
    server.two_factor.lock().unwrap()[0] = Some(true);
    let engine = signed_in(&server);
    server.offline.store(true, Ordering::SeqCst);
    let mut rt = window_on(engine.clone(), SettingsPane::Security);
    wait_for(&mut rt, "the page, offline", |rt| {
        text(rt, "row-security-password-value") == "Offline"
    });
    assert!(!says_anywhere(&rt, "Couldn't load this"));
    assert!(!says_anywhere(&rt, "3 signed in"), "nothing guessed");
    let before = server.asked("POST /api/v1/auth/logout");
    // Sign out of Drive is an Account row; its confirm is not drawn while Account cannot read (offline), so the
    // sign-out itself is asked of the source, as the confirm's button does.
    rt.update(|s, _| {
        s.account.source.as_mut().expect("the source").sign_out_this_app();
    });
    wait_for(&mut rt, "the sign-out", |_| !engine.has_session());
    wait_for(&mut rt, "its revoke, tried", |_| {
        server.asked("POST /api/v1/auth/logout") == before + 1
    });
}

#[test]
fn the_running_app_saves_the_name_and_draws_it_after_beebeeb_has_it() {
    let server = super::bound::bound();
    server.delay_ms.store(200, Ordering::SeqCst);
    let engine = server.signed_in();
    let mut rt = window_on(engine, SettingsPane::Account);
    wait_for(&mut rt, "the account", |rt| {
        text(rt, "row-account-name-value") == FIRST_NAME
    });
    click(&mut rt, "row-account-name");
    wait_for(&mut rt, "the Name page", |rt| rt.state.account.pane == Pane::Name);
    rt.update(|s, _| {
        let edit = &mut s.account.form.name;
        edit.text = super::bound::NEW_NAME.to_string();
        edit.anchor = edit.text.len();
        edit.focus = edit.text.len();
    });
    rt.frame(0.016);
    click(&mut rt, "btn-1");
    wait_for(&mut rt, "the new name on Account", |rt| {
        text(rt, "row-account-name-value") == super::bound::NEW_NAME
    });
    assert_eq!(server.name.lock().unwrap().as_deref(), Some(super::bound::NEW_NAME));
}
