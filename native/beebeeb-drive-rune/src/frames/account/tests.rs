//! Tests of the account sections: structure, keyboard, roles and names, and the step-up contract.
//!
//! Input is scripted: keys and presses go through Rune's `Runtime`, as a person's would.

use super::source::{AccountSource, BoardAccount, Password, ProductState, Purpose, Refused};
use super::{Dialog, Pane};
use crate::frames::settings::Intent;
use crate::shell::app::{Event, Screen, SettingsPane};
use crate::shell::host;
use crate::{init, view, State};
use rune::{Env, Key, KeyEvent, Mods, Runtime};

/// A window showing board frame `frame`.
pub(super) fn runtime(frame: &str) -> Runtime<State> {
    let mut state = init();
    assert!(super::scene(frame, &mut state), "{frame} is a built frame");
    window(state)
}

pub(super) fn window(state: State) -> Runtime<State> {
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (958.0, 638.0), env);
    // The app's own wiring (`shell::run`): the shell's keys first, then the frame's.
    rt.on_key = Some(host::on_key);
    rt.poll = Some(host::poll);
    rt.frame(0.0);
    rt
}

pub(super) fn find(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

pub(super) fn info(rt: &Runtime<State>, key: &str) -> rune::ElementInfo {
    find(rt, key).unwrap_or_else(|| panic!("no element keyed {key}"))
}

pub(super) fn says(rt: &Runtime<State>, key: &str) -> String {
    info(rt, key).text.unwrap_or_default()
}

pub(super) fn name(rt: &Runtime<State>, key: &str) -> String {
    info(rt, key).label.unwrap_or_default()
}

/// What a kit part of a row says: the text of `<row>-<part>` (`title`, `desc`, `value`).
pub(super) fn part(rt: &Runtime<State>, row: &str, part: &str) -> String {
    says(rt, &format!("{row}-{part}"))
}

/// Lets leaving elements finish leaving: Rune keeps them in the tree while they animate out.
pub(super) fn settle(rt: &mut Runtime<State>) {
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
}

pub(super) fn key(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

pub(super) fn click(rt: &mut Runtime<State>, key: &str) {
    let r = info(rt, key).rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

/// Tab until the element keyed `target` has focus; panics when focus never gets there.
pub(super) fn tab_to(rt: &mut Runtime<State>, target: &str) {
    for _ in 0..80 {
        if find(rt, target).is_some_and(|e| e.focused) {
            return;
        }
        key(rt, Key::Tab);
    }
    panic!("Tab never reaches {target}");
}

/// Focus the row keyed `item-<L>-<I>` the way a person does: Tab to it, or, in a roving list (one Tab stop),
/// Tab into the list and arrow down to it.
pub(super) fn row_to(rt: &mut Runtime<State>, target: &str) {
    let list = target
        .rsplit_once('-')
        .map(|(l, _)| format!("{l}-"))
        .expect("item-<L>-<I>");
    let is_row = |k: &str| {
        k.strip_prefix(list.as_str())
            .is_some_and(|i| i.chars().all(|c| c.is_ascii_digit()))
    };
    // A plain list: every row its own Tab stop.
    for _ in 0..80 {
        if find(rt, target).is_some_and(|e| e.focused) {
            return;
        }
        key(rt, Key::Tab);
    }
    // A roving list: its one stop, then the arrows.
    for _ in 0..80 {
        let now = rt
            .elements()
            .into_iter()
            .find(|e| e.focused && !e.exiting)
            .and_then(|e| e.key);
        if now.as_deref() == Some(target) {
            return;
        }
        if now.as_deref().is_some_and(is_row) {
            key(rt, Key::Home);
            for _ in 0..12 {
                if find(rt, target).is_some_and(|e| e.focused) {
                    return;
                }
                key(rt, Key::Down);
            }
            panic!("the arrows never reach {target}");
        }
        key(rt, Key::Tab);
    }
    panic!("Tab never reaches {target}");
}

fn tab_stops(rt: &mut Runtime<State>) -> Vec<String> {
    let mut stops: Vec<String> = Vec::new();
    for _ in 0..120 {
        key(rt, Key::Tab);
        let Some(now) = rt
            .elements()
            .into_iter()
            .find(|e| e.focused && !e.exiting)
            .and_then(|e| e.key)
        else {
            continue;
        };
        if stops.contains(&now) {
            break;
        }
        stops.push(now);
    }
    stops
}

pub(super) fn section(rt: &Runtime<State>) -> Option<SettingsPane> {
    match rt.state.shell.app.screen() {
        Screen::Settings(pane) => Some(pane),
        _ => None,
    }
}

fn source(rt: &Runtime<State>) -> &dyn AccountSource {
    rt.state.account.source.as_deref().expect("the fixture")
}

/// App lock and its delay, as the Security page is told them.
fn lock_facts(rt: &Runtime<State>) -> (bool, String) {
    source(rt).security_facts().app_lock.expect("the board knows app lock")
}

pub(super) fn asked(rt: &Runtime<State>) -> Vec<Intent> {
    rt.state.settings.intents.clone()
}

#[test]
fn every_built_frame_renders_and_names_no_city_and_no_provider() {
    // The table is the board's frames and each page's own scenes: count what is registered, not a number.
    use super::scenes as s;
    let registered = super::BOARD_FRAMES.len()
        + [
            s::account::SCENES.len(),
            s::activity::SCENES.len(),
            s::approve::SCENES.len(),
            s::delete::SCENES.len(),
            s::forms::SCENES.len(),
            s::passkeys::SCENES.len(),
            s::security_overview::SCENES.len(),
            s::sessions::SCENES.len(),
            s::two_factor::SCENES.len(),
        ]
        .iter()
        .sum::<usize>();
    assert_eq!(super::FRAMES.len(), registered, "the frames this lane built");
    let mut ids: Vec<&str> = super::FRAMES.iter().map(|(id, _)| *id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), registered, "every frame has its own id");
    for (frame, _) in super::FRAMES {
        let rt = runtime(frame);
        assert!(find(&rt, "caption-bar").is_some(), "{frame}: the same window");
        // DW-A83 is a screen of its own; behind DW-A72's confirm the board draws no heading.
        let title = match *frame {
            "DW-A83" => "title",
            "DW-A72" => "dlg-title",
            _ => "set-title",
        };
        assert_eq!(find(&rt, "set-main").is_some(), *frame != "DW-A83", "{frame}");
        assert_eq!(info(&rt, title).role, "heading", "{frame}");
        for e in rt.elements() {
            let words = format!("{} {}", e.text.unwrap_or_default(), e.label.unwrap_or_default()).to_lowercase();
            for banned in [
                "hetzner",
                "falkenstein",
                "nuremberg",
                "helsinki",
                "frankfurt",
                "amsterdam",
            ] {
                assert!(!words.contains(banned), "{frame} says {banned}: {words}");
            }
        }
    }
}

#[test]
fn the_settings_sidebar_leads_to_the_three_sections_and_back() {
    // From General (the settings lane's pane), by its sidebar: the shell routes, this lane draws.
    let mut state = init();
    assert!(crate::frames::settings::scene("DW-0701", &mut state));
    let mut rt = window(state);
    for (row, want, title) in [
        ("settings-account-head", SettingsPane::Account, "Account"),
        ("Security-row", SettingsPane::Security, "Security"),
    ] {
        click(&mut rt, row);
        assert_eq!(section(&rt), Some(want), "{row}");
        assert_eq!(says(&rt, "set-title"), title);
        assert_eq!(info(&rt, row).role, "link");
    }
    // Devices and sessions is a sub-page of Security: a route, no sidebar row; it lights Security.
    rt.update(|s, _| {
        crate::shell::host::dispatch(s, Event::OpenSettings(SettingsPane::DevicesAndSessions));
    });
    settle(&mut rt);
    assert_eq!(section(&rt), Some(SettingsPane::DevicesAndSessions));
    assert_eq!(says(&rt, "set-title"), "Devices and sessions");
    assert!(
        info(&rt, "Security-row").fill.a > 0.0,
        "Security is lit under its sub-page"
    );
    // And out again: another lane's section, then Drive.
    click(&mut rt, "General-row");
    assert_eq!(section(&rt), Some(SettingsPane::General));
    click(&mut rt, "settings-account-head");
    key(&mut rt, Key::Escape);
    assert_eq!(section(&rt), None, "Esc goes back to Drive");
}

#[test]
fn account_says_who_is_signed_in_and_the_phrase_row_is_text() {
    let mut rt = runtime("DW-A51");
    assert_eq!(part(&rt, "row-account-name", "value"), "Anna Visser");
    assert_eq!(part(&rt, "row-account-email", "value"), "anna@northwind.studio");
    // The recovery row reads 'Master key, shown once at sign-up'; it is not a button.
    let phrase = info(&rt, "row-account-master-key");
    assert_eq!(phrase.role, "listitem");
    assert_eq!(
        phrase.label.as_deref(),
        Some(part(&rt, "row-account-master-key", "title").as_str())
    );
    assert_eq!(part(&rt, "row-account-master-key", "value"), "Shown once at sign-up");
    let stops = tab_stops(&mut rt);
    assert!(
        !stops.iter().any(|k| k.starts_with("row-account-master-key")),
        "{stops:?}"
    );
    // The product states are text, not only colour.
    assert_eq!(part(&rt, "row-account-app-drive", "value"), "This app");
    assert_eq!(part(&rt, "row-account-app-vpn", "value"), "Signed in");
    assert_eq!(part(&rt, "row-account-app-pass", "value"), "Not signed in");
    assert!(
        !stops.iter().any(|k| k.starts_with("row-account-app-")),
        "a state is not a control"
    );

    // Name and email open their pages; the plan card sends to the website.
    tab_to(&mut rt, "row-account-name");
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::Name);
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.account.pane, Pane::Account, "Esc cancels");
    click(&mut rt, "row-account-email");
    assert_eq!(rt.state.account.pane, Pane::Email);
    key(&mut rt, Key::Escape);
    click(&mut rt, "plan-manage");
    assert_eq!(
        rt.state.account.dialog, None,
        "the plan is on the page: no dialog of its own (ACC-05)"
    );
    assert_eq!(asked(&rt), vec![Intent::Web("plan")]);
}

/// Privacy and Export my data are rows of Account that open the website's pages (they were rows of General).
#[test]
fn account_leads_to_privacy_and_to_the_data_export() {
    for (row, page) in [
        ("row-account-privacy", "privacy"),
        ("row-account-export", "export-my-data"),
    ] {
        let mut rt = runtime("DW-A51");
        tab_to(&mut rt, row); // brings the row into view: it is below the fold
        click(&mut rt, row);
        assert_eq!(asked(&rt), vec![Intent::Open(page)], "{row} by pointer");
        let mut rt = runtime("DW-A51");
        tab_to(&mut rt, row);
        key(&mut rt, Key::Enter);
        assert_eq!(asked(&rt), vec![Intent::Open(page)], "{row} by keyboard");
    }
}
/// Opens a confirm of the Security pane by its frame id (the rows that open them are Account's, set-03).
fn open_confirm(rt: &mut Runtime<State>, frame: &'static str) {
    rt.update(move |s, _| super::go(s, frame));
    settle(rt);
}

#[test]
fn signing_out_is_confirmed_and_enter_is_cancel() {
    let mut rt = runtime("DW-S01");
    // The rows that open the confirm are Account's (set-03); the confirm opens by its frame id.
    open_confirm(&mut rt, "DW-A57");
    assert_eq!(rt.state.account.dialog, Some(Dialog::SignOutApp));
    assert_eq!(info(&rt, "dlg").role, "dialog");
    assert_eq!(name(&rt, "dlg"), "Sign out of Drive?");
    assert!(says(&rt, "dlg-text-0").starts_with(&beebeeb_engine::os_words::for_this_os("This signs out this PC only.")));
    // Enter is Cancel (the safe choice): nothing is signed out, nothing is asked of the shell.
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.dialog, None);
    assert!(asked(&rt).is_empty());
    assert_eq!(section(&rt), Some(SettingsPane::Account), "the confirm is over Account");

    // Esc cancels, and leaves settings open.
    open_confirm(&mut rt, "DW-A57");
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.account.dialog, None);
    assert_eq!(section(&rt), Some(SettingsPane::Account), "the confirm is over Account");

    // The red button signs out this app only and opens Sign in.
    open_confirm(&mut rt, "DW-A57");
    assert_eq!(name(&rt, "btn-1"), "Sign out, destructive");
    tab_to(&mut rt, "btn-1");
    key(&mut rt, Key::Text(" ".into()));
    assert_eq!(asked(&rt), vec![Intent::Show("DW-A02")]);
    assert_eq!(
        source(&rt).products()[2].1,
        ProductState::SignedIn,
        "the other Beebeeb apps stay signed in"
    );
}

#[test]
fn signing_out_of_all_apps_is_its_own_confirm() {
    let mut rt = runtime("DW-S02a");
    assert_eq!(
        name(&rt, "dlg"),
        beebeeb_engine::os_words::for_this_os("Sign out of all Beebeeb apps on this PC?")
    );
    assert_eq!(says(&rt, "btn-1-label"), "Sign out of all");
    click(&mut rt, "btn-2");
    assert_eq!(rt.state.account.dialog, None, "Cancel");
    assert!(asked(&rt).is_empty());
    open_confirm(&mut rt, "DW-A57a");
    click(&mut rt, "btn-1");
    assert_eq!(asked(&rt), vec![Intent::Show("DW-A03")]);
    assert!(source(&rt).products().iter().all(|p| p.1 == ProductState::NotSignedIn));
}

#[test]
fn app_lock_turns_by_keyboard_and_without_it_there_is_no_time_choice() {
    let mut rt = runtime("DW-S01");
    let sw = info(&rt, "row-security-lock");
    assert_eq!(sw.role, "switch");
    assert!(sw.label.as_deref().is_some_and(|l| l.starts_with("Lock Beebeeb")));
    assert!(find(&rt, "row-security-lock-after").is_some());
    tab_to(&mut rt, "row-security-lock");
    key(&mut rt, Key::Text(" ".into()));
    assert!(!lock_facts(&rt).0);
    assert!(
        find(&rt, "row-security-lock-after").is_none(),
        "off: no time choice (DW-0716b)"
    );
    assert_eq!(
        says(&rt, "row-security-lock-desc"),
        beebeeb_engine::os_words::for_this_os("Off: anyone using this PC can open Beebeeb")
    );
    key(&mut rt, Key::Enter);
    assert!(lock_facts(&rt).0);
}

/// Fix-all 2, item 7a (run 1 and 2): the row said "Touch ID" on a Mac that has none. It says what opens the lock on THIS
/// computer: Touch ID where there is one, the account password where there is not; the off words are for both.
#[test]
fn the_lock_row_says_what_opens_the_lock_on_a_computer_with_and_without_touch() {
    {
        let _no_touch = crate::shell::biometrics::force(false);
        let mut rt = runtime("DW-S01");
        assert_eq!(says(&rt, "row-security-lock-desc"), "Opens with your account password");
        let every = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .flat_map(|e| [e.text, e.label])
            .flatten()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !every.contains("Touch ID") && !every.contains("Windows Hello"),
            "{every}"
        );
        // The delay menu is the same on both kinds of Mac.
        assert!(find(&rt, "row-security-lock-after").is_some());
        tab_to(&mut rt, "row-security-lock");
        key(&mut rt, Key::Text(" ".into()));
        assert_eq!(
            says(&rt, "row-security-lock-desc"),
            beebeeb_engine::os_words::for_this_os("Off: anyone using this PC can open Beebeeb")
        );
    }
    // A source that gives no delay: the one word of how it opens.
    {
        let _no_touch = crate::shell::biometrics::force(false);
        let mut state = init();
        assert!(super::scene("DW-S01", &mut state));
        state.account.source.as_mut().expect("the fixture").set_lock_after("");
        let rt = window(state);
        assert_eq!(says(&rt, "row-security-lock-desc"), "Opens with your account password");
    }
    // With Touch ID (the board's words): as it always was.
    let rt = runtime("DW-S01");
    assert_eq!(
        says(&rt, "row-security-lock-desc"),
        beebeeb_engine::os_words::for_this_os("Opens with Windows Hello")
    );
}

/// The real app's row: a source that gives no delay (nothing in this version acts on one) draws the switch and no
/// time choice, and says no "locks again after".
#[test]
fn app_lock_with_no_delay_draws_no_time_choice() {
    let mut state = init();
    assert!(super::scene("DW-S01", &mut state));
    state.account.source.as_mut().expect("the fixture").set_lock_after("");
    let rt = window(state);
    assert!(info(&rt, "row-security-lock")
        .label
        .as_deref()
        .is_some_and(|l| l.starts_with("Lock Beebeeb")));
    assert!(
        find(&rt, "row-security-lock-after").is_none(),
        "no delay: no time choice"
    );
    assert_eq!(
        says(&rt, "row-security-lock-desc"),
        beebeeb_engine::os_words::for_this_os("Opens with Windows Hello")
    );
}

#[test]
fn a_device_is_signed_out_after_its_confirm_and_this_pc_has_no_button() {
    let mut rt = runtime("DW-A55");
    let sessions = source(&rt).sessions();
    let iphone = sessions[1].name.clone();
    assert!(
        name(&rt, "dev-0").starts_with(&format!("Sign out {iphone}")),
        "a device row is its sign-out button"
    );
    assert_eq!(part(&rt, "dev-0", "title"), iphone);
    assert!(
        !says(&rt, "dev-this-value").is_empty(),
        "this computer says it is this one"
    );
    assert!(!info(&rt, "dev-this").focusable, "and has no button");
    let stops = tab_stops(&mut rt);
    assert_eq!(
        stops.iter().filter(|k| k.starts_with("dev-")).count(),
        4,
        "three devices and Sign out everywhere else: {stops:?}"
    );
    assert!(!stops.iter().any(|k| k == "dev-this"), "{stops:?}");
    tab_to(&mut rt, "dev-0");
    key(&mut rt, Key::Enter);
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::SignOutDevice("dev-iphone".into()))
    );
    assert_eq!(says(&rt, "dlg-title"), format!("Sign out {iphone}?"));
    // The red button is labelled with the device name.
    assert_eq!(name(&rt, "btn-0"), format!("Sign out {iphone}, destructive"));
    // Enter is Cancel.
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.dialog, None);
    assert_eq!(source(&rt).sessions().len(), 4, "nothing was signed out");

    click(&mut rt, "dev-0");
    click(&mut rt, "btn-0");
    assert_eq!(rt.state.account.dialog, None);
    let left: Vec<String> = source(&rt).sessions().into_iter().map(|s| s.name).collect();
    assert_eq!(
        left,
        ["Anna-Laptop", "Studio-PC (bb)", "Chrome on Windows"],
        "the row disappears"
    );
    assert_eq!(part(&rt, "dev-0", "title"), "Studio-PC (bb)");
}
#[test]
fn signing_out_everywhere_else_keeps_this_pc() {
    let mut rt = runtime("DW-A55");
    click(&mut rt, "dev-all");
    assert_eq!(rt.state.account.dialog, Some(Dialog::SignOutElsewhere));
    key(&mut rt, Key::Escape);
    assert_eq!(source(&rt).sessions().len(), 4, "Esc cancels");
    click(&mut rt, "dev-all");
    click(&mut rt, "btn-0");
    let left = source(&rt).sessions();
    assert_eq!(left.len(), 1);
    assert!(left[0].this_device);
    assert!(
        find(&rt, "dev-0").is_none(),
        "no other device: nothing left to sign out"
    );
}
#[test]
fn nothing_stays_open_across_leaving_the_section_and_coming_back() {
    let mut rt = runtime("DW-S02");
    assert!(find(&rt, "dlg").is_some());
    key(&mut rt, Key::Escape); // the confirm
    key(&mut rt, Key::Escape); // settings
    assert_eq!(section(&rt), None);
    let mut rt = runtime("DW-A67");
    click(&mut rt, "settings-account-head");
    click(&mut rt, "Security-row");
    assert_eq!(rt.state.account.pane, Pane::Security, "a section opens on its own pane");
    assert_eq!(says(&rt, "set-title"), "Security");
}

#[test]
fn a_build_that_ships_never_shows_the_sample_content() {
    assert!(super::source::first(false).is_none());
    let mut state = init();
    assert!(super::scene("DW-A51", &mut state));
    state.account.source = None;
    let rt = window(state);
    assert!(find(&rt, "set-main").is_none(), "no pane of sample values");
    for e in rt.elements() {
        let words = format!("{} {}", e.text.unwrap_or_default(), e.label.unwrap_or_default());
        assert!(!words.contains("Anna") && !words.contains("northwind"), "{words}");
    }
}

#[test]
fn the_fixture_is_the_board() {
    let board = BoardAccount::new();
    let sec = board.security();
    assert_eq!(
        (
            sec.password_changed.as_str(),
            sec.two_factor,
            sec.passkeys,
            sec.sessions
        ),
        ("3 weeks ago", true, 2, 4)
    );
    assert_eq!(super::source::score(&board.factors()), (7, 7));
    assert_eq!(
        super::source::score(&BoardAccount::new().without_passkeys().factors()),
        (6, 7)
    );
    let countries: Vec<String> = board.sessions().into_iter().map(|s| s.country).collect();
    assert!(
        countries.iter().all(|c| c.len() == 2),
        "a country in two letters, never a city"
    );
}

/// The step-up contract: the password goes into `step_up` and nowhere else; what comes back
/// is a confirmation for one purpose, used once; nothing the fixture "sends" holds the password.
#[test]
fn a_step_up_takes_the_password_and_hands_back_a_confirmation_never_text() {
    const SECRET: &str = "correct horse battery staple";
    let mut board = BoardAccount::new();
    assert_eq!(
        board
            .step_up(Password::from_field("not the password"), Purpose::DeleteAccount)
            .map(|_| ())
            .unwrap_err(),
        Refused::WrongPassword
    );
    let confirmation = board
        .step_up(Password::from_field(SECRET), Purpose::ChangePassword)
        .expect("the right password");
    assert_eq!(confirmation.purpose(), Purpose::ChangePassword);
    let shown = format!("{confirmation:?}");
    assert_eq!(
        shown, "StepUp(ChangePassword)",
        "no handle and no secret in what a log would print"
    );
    assert_eq!(board.wire.len(), 2);
    for sent in &board.wire {
        assert!(!sent.contains(SECRET) && !sent.contains("not the password"), "{sent}");
        assert!(sent.starts_with("POST auth/step-up"), "{sent}");
    }
    // For another purpose it is worth nothing; for its own, once.
    let other = board
        .step_up(Password::from_field(SECRET), Purpose::TwoFactor)
        .expect("the right password");
    assert!(!board.redeem(other, Purpose::DeleteAccount));
    assert!(board.redeem(confirmation, Purpose::ChangePassword));
    assert!(Password::from_field("").is_empty());
}

/// A secret that passed through the source is in no element's text and in no label, on any
/// built frame (the trees a screen reader, the frame gate and the feedback mode read).
#[test]
fn a_seeded_secret_is_in_no_element_tree_and_no_label() {
    const SECRET: &str = "correct horse battery staple";
    for (frame, _) in super::FRAMES {
        let mut state = init();
        assert!(super::scene(frame, &mut state));
        let granted = state
            .account
            .source
            .as_mut()
            .expect("the fixture")
            .step_up(Password::from_field(SECRET), Purpose::ChangePassword);
        assert!(granted.is_ok());
        let rt = window(state);
        let mut seen = 0;
        for e in rt.elements() {
            seen += 1;
            let words = format!(
                "{} {} {}",
                e.key.unwrap_or_default(),
                e.text.unwrap_or_default(),
                e.label.unwrap_or_default()
            );
            assert!(
                !words.contains(SECRET) && !words.contains("battery"),
                "{frame}: {words}"
            );
        }
        assert!(seen > 40, "{frame}: the tree was read ({seen} elements)");
    }
}

// ---------------------------------------------------------------------------
// The pages with a field, a code or a secret (DW-A58 to DW-A83)
// ---------------------------------------------------------------------------

use super::form;
use super::source::{Deletion, Strength, BOARD_CODE, BOARD_EMAIL_CODE, BOARD_PASSWORD};

/// Everything a screen reader, the frame gate or the feedback mode could read of the window.
fn every_word(rt: &Runtime<State>) -> String {
    rt.elements()
        .into_iter()
        .map(|e| {
            format!(
                "{} {} {}\n",
                e.key.unwrap_or_default(),
                e.text.unwrap_or_default(),
                e.label.unwrap_or_default()
            )
        })
        .collect()
}

/// The typed passwords, the two-factor key, the backup codes and a typed code are in no
/// element's key, text or label: each is drawn by a secure node. (Seen red: `codes()` without
/// `.secure()` puts 48271590 in the tree and fails this.)
#[test]
fn typed_and_shown_secrets_are_in_no_element_tree_and_no_label() {
    const TYPED: &str = "seeded-secret-hunter2";
    let mut state = init();
    assert!(super::scene("DW-A67", &mut state));
    for edit in [
        &mut state.account.form.current,
        &mut state.account.form.new,
        &mut state.account.form.again,
    ] {
        form::type_in(edit, TYPED);
    }
    let words = every_word(&window(state));
    assert!(words.contains("Change password"), "the page was read");
    assert!(!words.contains(TYPED) && !words.contains("hunter2"), "{words}");

    let words = every_word(&runtime("DW-A69"));
    assert!(words.contains("Or enter this key"), "the page was read");
    for secret in ["JBSW", "3PXP", "EHPK"] {
        assert!(!words.contains(secret), "the set-up key is in the tree: {words}");
    }
    let words = every_word(&runtime("DW-A70"));
    assert!(words.contains("Save your backup codes"), "the page was read");
    for code in ["48271590", "30617724", "04198873"] {
        assert!(!words.contains(code), "a backup code is in the tree: {words}");
    }
    let mut state = init();
    assert!(super::scene("DW-A80", &mut state));
    form::type_in(&mut state.account.form.code, "913577");
    let words = every_word(&window(state));
    assert!(words.contains("6-digit code"), "the input is named");
    assert!(!words.contains("913577"), "a typed code is in the tree: {words}");
}

/// Changing the password: a wrong current password changes nothing and keeps the new one
/// (DW-A68); the right one goes through the step-up, and no request holds either password.
#[test]
fn the_password_changes_through_the_step_up_and_is_in_no_request() {
    const NEW: &str = "a new long passphrase 42";
    let mut rt = runtime("DW-A67");
    rt.update(|s, _| {
        let f = &mut s.account.form;
        form::type_in(&mut f.current, "not the password");
        form::type_in(&mut f.new, NEW);
        form::type_in(&mut f.again, NEW);
    });
    settle(&mut rt);
    click(&mut rt, "btn-1");
    assert_eq!(rt.state.account.pane, Pane::Password);
    assert_eq!(
        says(&rt, "field-0-msg"),
        "Current password is incorrect. Nothing was changed."
    );
    assert_eq!(rt.state.account.form.new.text, NEW, "the new password is kept");
    assert!(
        rt.state.account.form.current.text.is_empty(),
        "the current one is retyped"
    );
    assert_eq!(
        source(&rt).security_facts().password_changed.unwrap_or_default(),
        "3 weeks ago"
    );

    rt.update(|s, _| form::type_in(&mut s.account.form.current, BOARD_PASSWORD));
    settle(&mut rt);
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::Security, "back to Sign-in and security");
    assert_eq!(
        source(&rt).security_facts().password_changed.unwrap_or_default(),
        "Just now"
    );
    assert!(
        rt.state.account.form.new.text.is_empty(),
        "nothing typed outlives the page"
    );

    // The same on the source, where the requests can be read.
    let mut board = BoardAccount::new();
    let confirmation = board
        .step_up(Password::from_field(BOARD_PASSWORD), Purpose::ChangePassword)
        .expect("the right password");
    assert!(board.change_password(confirmation, Password::from_field(NEW)).is_ok());
    let wrong = board
        .step_up(Password::from_field(BOARD_PASSWORD), Purpose::ChangeEmail)
        .expect("the right password");
    assert_eq!(
        board.change_password(wrong, Password::from_field(NEW)),
        Err(Refused::NotConfirmed),
        "a confirmation for something else changes nothing"
    );
    assert_eq!(
        board.password_strength(&Password::from_field("short")),
        Strength::TooShort
    );
    for sent in &board.wire {
        assert!(!sent.contains(NEW) && !sent.contains(BOARD_PASSWORD), "{sent}");
    }
}

/// Review of desktop#423, P2 #9: a change whose end is not known (its finish left and no answer refused it) is said
/// as such under the current password, never as "Nothing was changed".
#[test]
fn a_password_change_that_may_have_been_made_says_so() {
    let mut rt = runtime("DW-A67");
    rt.update(|s, _| s.account.form.problem = Some(form::Problem::Unconfirmed));
    settle(&mut rt);
    assert_eq!(
        says(&rt, "field-0-msg"),
        "We couldn't confirm the change. Try signing in with your new password; if that fails, use your old one."
    );
}

/// Name and email: an empty name is refused in the board's words; the email changes only once
/// the code from the new address is entered.
#[test]
fn a_name_is_saved_by_enter_and_an_email_changes_after_its_code() {
    let mut rt = runtime("DW-A64");
    assert!(info(&rt, form::NAME_KEY).focused, "the name field opens in focus");
    rt.update(|s, _| form::type_in(&mut s.account.form.name, "  "));
    settle(&mut rt);
    key(&mut rt, Key::Enter);
    assert_eq!(says(&rt, "field-0-msg"), "A name can't be empty.");
    rt.update(|s, _| form::type_in(&mut s.account.form.name, "Anna de Visser"));
    settle(&mut rt);
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::Account);
    assert_eq!(source(&rt).identity().name, "Anna de Visser");

    let mut rt = runtime("DW-A65");
    rt.update(|s, _| form::type_in(&mut s.account.form.current, BOARD_PASSWORD));
    settle(&mut rt);
    click(&mut rt, "btn-1");
    assert_eq!(rt.state.account.pane, Pane::EmailCode);
    assert!(!info(&rt, "btn-1").focusable, "Confirm waits for eight digits");
    assert_eq!(source(&rt).identity().email, "anna@northwind.studio", "not changed yet");
    rt.update(|s, _| form::type_in(&mut s.account.form.code, BOARD_EMAIL_CODE));
    settle(&mut rt);
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::Account);
    assert_eq!(source(&rt).identity().email, "anna.visser@northwind.studio");
}

/// Two-factor: a wrong code turns nothing off; the right one does; Esc cancels the confirm.
#[test]
fn two_factor_turns_off_only_with_a_current_code() {
    let mut rt = runtime("DW-A71");
    assert_eq!(part(&rt, "row-two-factor-status", "value"), "On");
    click(&mut rt, "row-two-factor-turn-off");
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::Code(super::CodeFor::TurnOffTwoFactor))
    );
    assert_eq!(name(&rt, "btn-0"), "Turn off, destructive");
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.account.dialog, None, "Esc cancels");
    click(&mut rt, "row-two-factor-turn-off");
    rt.update(|s, _| form::type_in(&mut s.account.form.code, "000000"));
    settle(&mut rt);
    click(&mut rt, "btn-0");
    assert_eq!(says(&rt, "code-msg"), "Incorrect code. Try again.");
    assert!(source(&rt).two_factor().on, "nothing changed");
    rt.update(|s, _| form::type_in(&mut s.account.form.code, BOARD_CODE));
    settle(&mut rt);
    key(&mut rt, Key::Enter);
    assert!(!source(&rt).two_factor().on);
    assert_eq!(rt.state.account.pane, Pane::Security);
}
/// Passkeys: the menu's Remove asks first, Enter in the confirm is Cancel, and the last
/// passkey that can unlock the data gets the bold warning.
#[test]
fn a_passkey_is_removed_only_after_its_confirm() {
    let mut rt = runtime("DW-A73");
    let first = "row-passkeys-0";
    assert_eq!(
        name(&rt, first),
        format!("{}, {}", part(&rt, first, "title"), part(&rt, first, "desc")),
        "a passkey is named by its title and its line"
    );
    click(&mut rt, "row-passkeys-0-more");
    assert_eq!(name(&rt, "pop-0-item-1"), "Remove");
    click(&mut rt, "pop-0-item-1");
    assert_eq!(says(&rt, "dlg-title"), format!("Remove {}?", part(&rt, first, "title")));
    assert!(find(&rt, "dlg-bold-box").is_some(), "the warning in bold");
    key(&mut rt, Key::Enter);
    assert_eq!(source(&rt).passkeys().len(), 2, "Enter is Cancel");
    click(&mut rt, "row-passkeys-0-more");
    click(&mut rt, "pop-0-item-1");
    click(&mut rt, "btn-0");
    assert_eq!(source(&rt).passkeys().len(), 1);
    // Adding a passkey (Windows Hello) is offered only in the Windows skin, where the source can add one: the
    // skin is the platform's own here (a process-wide override a parallel test must not flip), so the page offers
    // it on Windows and not on a Mac (win-28).
    let can_add = crate::ui::skin::current() == crate::ui::skin::Skin::Windows && source(&rt).can_add_passkey();
    assert_eq!(
        find(&rt, "passkeys-add").is_some(),
        can_add,
        "Add a passkey is offered exactly where this PC can add one"
    );
}
/// Deleting the account: every step in order, nothing scheduled until the link is used, a
/// wrong code keeps the proof of the password, and the undo asks the password (D-P40-11) and
/// ends on its own screen. No length of time is written in the copy: the date is the source's.
#[test]
fn deleting_the_account_takes_four_steps_and_can_be_undone() {
    let mut rt = runtime("DW-A58");
    assert_eq!(
        says(&rt, "set-sub"),
        "After you confirm by email, you can still undo it until a date we show you. After that, it can't be undone."
    );
    assert_eq!(name(&rt, "btn-1"), "Continue, destructive");
    rt.update(|s, _| form::type_in(&mut s.account.form.current, "wrong"));
    settle(&mut rt);
    click(&mut rt, "btn-1");
    assert_eq!(says(&rt, "field-0-msg"), "Incorrect password. Nothing was deleted.");
    rt.update(|s, _| form::type_in(&mut s.account.form.current, BOARD_PASSWORD));
    settle(&mut rt);
    click(&mut rt, "btn-1");
    assert_eq!(rt.state.account.pane, Pane::DeleteFactor);
    assert!(!info(&rt, "btn-1").focusable, "Continue waits for six digits");
    rt.update(|s, _| form::type_in(&mut s.account.form.code, "000000"));
    settle(&mut rt);
    click(&mut rt, "btn-1");
    assert_eq!(
        rt.state.account.pane,
        Pane::DeleteFactor,
        "a wrong code stays on step 2"
    );
    assert!(
        rt.state.account.form.confirmation.is_some(),
        "the proof of the password stands: the code is retyped, the password is not asked again"
    );
    assert_eq!(says(&rt, "code-msg"), "Incorrect code. Nothing was deleted.");
    assert_eq!(source(&rt).deletion(), Deletion::None);
    rt.update(|s, _| form::type_in(&mut s.account.form.code, BOARD_CODE));
    settle(&mut rt);
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::DeleteLink);
    assert_eq!(source(&rt).deletion(), Deletion::LinkSent, "nothing is scheduled yet");
    click(&mut rt, "btn-0");
    assert_eq!(rt.state.account.pane, Pane::DeleteScheduled);
    assert_eq!(
        says(&rt, "set-sub"),
        "Your account will be deleted after 8 November at 19:42."
    );
    // Undo asks the account password first, in a dialog over the page.
    click(&mut rt, "btn-0");
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::DeletionPassword(super::delete::DeletionAsk::Undo))
    );
    assert!(
        matches!(source(&rt).deletion(), Deletion::Scheduled { .. }),
        "nothing changed yet"
    );
    rt.update(|s, _| form::type_in(&mut s.account.form.current, "wrong"));
    settle(&mut rt);
    click(&mut rt, "btn-4");
    assert_eq!(says(&rt, "field-0-msg"), "Incorrect password. Nothing changed.");
    assert_eq!(rt.state.account.pane, Pane::DeleteScheduled);
    assert!(
        matches!(source(&rt).deletion(), Deletion::Scheduled { .. }),
        "a wrong password changes nothing"
    );
    assert!(
        rt.state.account.form.current.text.is_empty(),
        "the typed password goes with the press"
    );
    rt.update(|s, _| form::type_in(&mut s.account.form.current, BOARD_PASSWORD));
    settle(&mut rt);
    click(&mut rt, "btn-4");
    assert_eq!(rt.state.account.pane, Pane::DeleteUndone);
    assert_eq!(rt.state.account.dialog, None);
    assert_eq!(says(&rt, "title"), "Deletion cancelled");
    assert_eq!(source(&rt).deletion(), Deletion::None);

    let mut board = BoardAccount::new();
    assert!(!board.stop_activity_confirmed(Password::from_field("not the password")));
    assert!(board.activity().is_some(), "a wrong password stops nothing");
}

/// Cancel deletion (DW-A81) asks the account password first (D-P40-11): a wrong one changes
/// nothing, Esc closes the ask, and the right one cancels.
#[test]
fn cancelling_a_deletion_asks_the_password_first() {
    let mut rt = runtime("DW-A81");
    assert_eq!(name(&rt, "btn-1"), "Cancel deletion");
    click(&mut rt, "btn-1");
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::DeletionPassword(super::delete::DeletionAsk::Cancel))
    );
    assert_eq!(source(&rt).deletion(), Deletion::LinkSent, "nothing changed yet");
    rt.update(|s, _| form::type_in(&mut s.account.form.current, "wrong"));
    settle(&mut rt);
    click(&mut rt, "btn-4");
    assert_eq!(says(&rt, "field-0-msg"), "Incorrect password. Nothing changed.");
    assert_eq!(
        source(&rt).deletion(),
        Deletion::LinkSent,
        "a wrong password changes nothing"
    );
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.account.dialog, None, "Esc closes the ask");
    assert_eq!(source(&rt).deletion(), Deletion::LinkSent);
    click(&mut rt, "btn-1");
    rt.update(|s, _| form::type_in(&mut s.account.form.current, BOARD_PASSWORD));
    settle(&mut rt);
    click(&mut rt, "btn-4");
    assert_eq!(rt.state.account.dialog, None);
    assert_eq!(
        rt.state.account.pane,
        Pane::Account,
        "back on the page the deletion started from"
    );
    assert_eq!(source(&rt).deletion(), Deletion::None);
}
/// The board's sample devices, word for word (DW-A55's rows, DW-A56's sentence): the confirm
/// says what the source gives for THAT device, and a device with one app gets the plain form.
#[test]
fn the_confirm_names_the_apps_the_source_gives_for_that_device() {
    let board = BoardAccount::new();
    let rows: Vec<(String, String)> = board.sessions().into_iter().map(|s| (s.name, s.apps)).collect();
    let rows: Vec<(&str, &str)> = rows.iter().map(|(n, a)| (n.as_str(), a.as_str())).collect();
    assert_eq!(
        rows,
        vec![
            ("Anna-Laptop", "Drive, Drive"),
            ("Anna's iPhone", "Drive, Pass"),
            ("Studio-PC (bb)", "Command line"),
            ("Chrome on Windows", "Drive web"),
        ],
        "DW-A55, as the board draws it"
    );
    let mut rt = runtime("DW-A56");
    assert_eq!(says(&rt, "dlg-title"), "Sign out Anna's iPhone?");
    assert!(
        says(&rt, "dlg-text-0").starts_with("Drive and Drive on that device are signed out the next time"),
        "DW-A56, as the board draws it"
    );
    // Another source, another device: its own apps, never the sample's.
    rt.update(|s, _| {
        s.account.dialog = None;
        let source = s.account.source.as_deref_mut().expect("the fixture");
        source.sign_out_device("dev-iphone");
    });
    settle(&mut rt);
    assert!(source(&rt).sessions().iter().all(|s| s.name != "Anna's iPhone"));
    click(&mut rt, "dev-0");
    assert_eq!(says(&rt, "dlg-title"), "Sign out Studio-PC (bb)?");
    assert!(
        says(&rt, "dlg-text-0").starts_with("The Beebeeb apps on that device are signed out"),
        "one app there: no pair of names"
    );
}

/// Sign-in activity (DW-A77 to DW-A79): turning it off asks the account password first (DW-A78), Esc and a wrong
/// password stop nothing, the right password stops it, and turning it on asks nothing.
#[test]
fn sign_in_activity_stops_only_after_the_password() {
    let mut rt = runtime("DW-A77");
    assert_eq!(info(&rt, "row-activity-record").role, "switch");
    assert!(source(&rt).activity().is_some());
    tab_to(&mut rt, "row-activity-record");
    key(&mut rt, Key::Text(" ".into()));
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::Code(super::CodeFor::StopActivity)),
        "the switch opens the confirm (DW-A78)"
    );
    assert!(source(&rt).activity().is_some(), "nothing stops before the password");
    assert_eq!(info(&rt, "dlg").role, "dialog");
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.account.dialog, None, "Esc cancels");
    assert!(source(&rt).activity().is_some());
    assert_eq!(section(&rt), Some(SettingsPane::Security), "and settings stays open");

    click(&mut rt, "row-activity-record");
    rt.update(|s, _| form::type_in(&mut s.account.form.current, "not the password"));
    settle(&mut rt);
    key(&mut rt, Key::Enter);
    assert!(source(&rt).activity().is_some(), "a wrong password stops nothing");
    click(&mut rt, "row-activity-record");
    rt.update(|s, _| form::type_in(&mut s.account.form.current, BOARD_PASSWORD));
    settle(&mut rt);
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.dialog, None);
    assert!(source(&rt).activity().is_none(), "the log is off (DW-A79)");

    // On again: no confirm, a new log starts at once.
    click(&mut rt, "row-activity-record");
    assert_eq!(rt.state.account.dialog, None);
    assert!(source(&rt).activity().is_some());
}
/// DW-A82's second button: "Sign out" asks the app's own sign-out question over Sign-in and
/// security (DW-A57); cancelling it signs nothing out and the deletion stays scheduled.
#[test]
fn sign_out_on_the_scheduled_page_asks_the_sign_out_question() {
    let mut rt = runtime("DW-A82");
    assert_eq!(rt.state.account.pane, Pane::DeleteScheduled);
    let scheduled = source(&rt).deletion();
    assert_eq!(says(&rt, "btn-1-label"), "Sign out");
    tab_to(&mut rt, "btn-1");
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::Security);
    assert_eq!(rt.state.account.dialog, Some(Dialog::SignOutApp));
    assert_eq!(name(&rt, "dlg"), "Sign out of Drive?");
    // Enter is Cancel (the safe choice).
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.dialog, None);
    assert!(asked(&rt).is_empty(), "nobody was signed out");
    assert_eq!(source(&rt).deletion(), scheduled, "the deletion stays scheduled");
}

// ---- The plan (DW-0708) and App lock's delay (DW-0716, DW-0716b) ----

#[test]
fn the_plan_card_shows_the_plan_read_only_and_manage_leaves_for_the_website() {
    let mut rt = runtime("DW-A51");
    assert!(part(&rt, "summary-account-plan", "title").ends_with("1 TB"));
    assert!(part(&rt, "summary-account-plan", "line").contains("14 Mar 2027"));
    assert!(find(&rt, "plan-meter").is_some(), "the share that is used");
    tab_to(&mut rt, "plan-manage");
    key(&mut rt, Key::Enter);
    assert_eq!(asked(&rt), vec![Intent::Web("plan")]);
    assert_eq!(rt.state.account.dialog, None, "no dialog opens");
    assert_eq!(
        section(&rt),
        Some(SettingsPane::Account),
        "and settings stays on Account"
    );
    // Esc leaves settings, as on any page without a dialog.
    key(&mut rt, Key::Escape);
    assert_eq!(section(&rt), None);
}
#[test]
fn the_plan_scene_is_account_with_the_plan_on_the_page_and_holds_no_buy_button() {
    // DW-0708 still arrives (a link to it lands on Account): there is no plan dialog any more (ACC-05).
    let rt = runtime("DW-0708");
    assert_eq!(rt.state.account.dialog, None);
    assert_eq!(rt.state.account.pane, Pane::Account);
    assert!(find(&rt, "dlg").is_none());
    let buttons: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "button" && e.key.as_deref().is_some_and(|k| k.starts_with("plan-")))
        .filter_map(|e| e.label)
        .collect();
    assert_eq!(buttons, vec!["Manage on beebeeb.io, opens in the browser"]);
}
#[test]
fn a_plan_nobody_can_describe_opens_the_website_instead_of_an_empty_dialog() {
    let mut rt = runtime("DW-A51");
    rt.update(|s, _| s.account.source = Some(Box::new(BoardAccount::new().without_plan_details())));
    settle(&mut rt);
    click(&mut rt, "plan-manage");
    assert_eq!(rt.state.account.dialog, None);
    assert!(find(&rt, "dlg").is_none());
    assert_eq!(asked(&rt), vec![Intent::Web("plan")]);
}
#[test]
fn the_delay_menu_opens_on_the_current_choice_and_the_keys_choose() {
    let mut rt = runtime("DW-S01");
    tab_to(&mut rt, "row-security-lock-after");
    key(&mut rt, Key::Enter);
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::LockDelay(Some(1))),
        "on 5 min, the current choice"
    );
    assert_eq!(asked(&rt), Vec::new(), "nothing is asked of the shell");
    assert_eq!(info(&rt, "menu-0").role, "menu");
    let labels: Vec<String> = (0..4).map(|i| says(&rt, &format!("menu-0-item-{i}-label"))).collect();
    assert_eq!(labels, vec!["Immediately", "5 min", "30 min", "60 min"]);
    assert!(
        find(&rt, "menu-0-item-1-check").is_some(),
        "the current choice is checked"
    );
    assert!(find(&rt, "menu-0-item-2-check").is_none());
    // The menu hangs from its pop-up's right edge (it flips above it when there is no room below).
    let (menu, pop) = (info(&rt, "menu-0").rect, info(&rt, "row-security-lock-after-menu").rect);
    assert!(
        ((menu[0] + menu[2]) - (pop[0] + pop[2])).abs() < 1.5,
        "{menu:?} from {pop:?}"
    );
    key(&mut rt, Key::Down);
    assert_eq!(rt.state.account.dialog, Some(Dialog::LockDelay(Some(2))));
    key(&mut rt, Key::End);
    assert_eq!(rt.state.account.dialog, Some(Dialog::LockDelay(Some(3))));
    key(&mut rt, Key::Down);
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::LockDelay(Some(3))),
        "the last stays the last"
    );
    key(&mut rt, Key::Up);
    key(&mut rt, Key::Enter);
    assert_eq!(lock_facts(&rt).1, "30 min");
    assert_eq!(rt.state.account.dialog, None, "the pop-up closes");
    assert_eq!(says(&rt, "row-security-lock-after-menu-label"), "30 min");
    assert_eq!(rt.state.account.pane, Pane::Security);
}

#[test]
fn the_delay_menu_takes_a_press_and_esc_changes_nothing() {
    let mut rt = runtime("DW-S03");
    assert_eq!(rt.state.account.dialog, Some(Dialog::LockDelay(Some(1))));
    key(&mut rt, Key::Home);
    assert_eq!(
        rt.state.account.dialog,
        Some(Dialog::LockDelay(Some(0))),
        "Home is the first"
    );
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.account.dialog, None);
    assert_eq!(lock_facts(&rt).1, "5 min", "Esc chooses nothing");
    assert_eq!(section(&rt), Some(SettingsPane::Security), "and settings stays open");
    click(&mut rt, "row-security-lock-after");
    click(&mut rt, "menu-0-item-3");
    assert_eq!(lock_facts(&rt).1, "60 min");
    assert!(find(&rt, "menu-0").is_none());
}

#[test]
fn with_the_lock_off_there_is_no_delay_and_turning_it_on_brings_it_back() {
    let mut rt = runtime("DW-S03b");
    assert!(!lock_facts(&rt).0);
    assert!(find(&rt, "row-security-lock-after").is_none(), "no time choice");
    assert!(find(&rt, "menu-0").is_none());
    assert_eq!(
        says(&rt, "row-security-lock-desc"),
        beebeeb_engine::os_words::for_this_os("Off: anyone using this PC can open Beebeeb")
    );
    // Asking for the menu while the lock is off opens nothing.
    rt.update(|s, _| super::go(s, "DW-0716"));
    settle(&mut rt);
    assert_eq!(rt.state.account.dialog, None);
    click(&mut rt, "row-security-lock");
    assert!(lock_facts(&rt).0, "DW-0716");
    assert_eq!(
        says(&rt, "row-security-lock-desc"),
        beebeeb_engine::os_words::for_this_os("Opens with Windows Hello")
    );
    assert!(find(&rt, "row-security-lock-after").is_some());
}

#[test]
fn neither_the_plan_nor_the_delay_menu_is_a_secret_screen() {
    for frame in ["DW-0708", "DW-S03", "DW-S03b"] {
        let rt = runtime(frame);
        assert!(!rt.state.account.shows_secret(), "{frame}");
        // No field of any kind: nothing is typed on these three.
        assert!(
            rt.elements()
                .into_iter()
                .all(|e| e.role != "textbox" || e.key.as_deref() == Some("settings-search-input")),
            "{frame} has a field"
        );
    }
}

#[test]
fn a_stored_delay_the_menu_does_not_have_checks_no_row() {
    // Another build's value: the pop-up button shows it, and the menu must not contradict it
    // by checking a delay of its own (least of all "Immediately", the strictest).
    let mut rt = runtime("DW-S01");
    rt.update(|s, _| {
        if let Some(source) = s.account.source.as_mut() {
            source.set_lock_after("15 min");
        }
    });
    settle(&mut rt);
    assert_eq!(says(&rt, "row-security-lock-after-menu-label"), "15 min");
    click(&mut rt, "row-security-lock-after");
    assert_eq!(rt.state.account.dialog, Some(Dialog::LockDelay(None)));
    for i in 0..4 {
        assert!(
            find(&rt, &format!("menu-0-item-{i}-check")).is_none(),
            "row {i} is checked"
        );
        assert_eq!(info(&rt, &format!("menu-0-item-{i}")).fill.a, 0.0, "row {i} is hot");
    }
    // Enter with no row under the keys takes nothing; the stored delay stays.
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.dialog, None);
    assert_eq!(lock_facts(&rt).1, "15 min");
    // The keys still reach every row: Down starts at the first.
    click(&mut rt, "row-security-lock-after");
    key(&mut rt, Key::Down);
    assert_eq!(rt.state.account.dialog, Some(Dialog::LockDelay(Some(0))));
    key(&mut rt, Key::Enter);
    assert_eq!(lock_facts(&rt).1, "Immediately", "chosen, not assumed");
}

/// Review of desktop#427 (P1, twice): a password change that is still out when the page is left and opened again.
/// The page says so (in words, fields not editable, Change off), a second change is never sent, and the answer that
/// lands is that change's: shown as its result, never as a password the person did not send.
#[test]
fn a_change_that_is_still_out_is_shown_as_out_when_the_page_comes_back_and_its_answer_is_its_own() {
    use super::source::{Answered, BoardAccount, HeldCalls};
    const A: &str = "the first long passphrase 42";
    const B: &str = "a second long passphrase 77";
    let held = HeldCalls::default();
    let mut rt = runtime("DW-A67");
    rt.update(|s, _| s.account.source = Some(Box::new(BoardAccount::new().holding_calls(held.clone()))));
    rt.update(|s, _| {
        let f = &mut s.account.form;
        form::type_in(&mut f.current, BOARD_PASSWORD);
        form::type_in(&mut f.new, A);
        form::type_in(&mut f.again, A);
    });
    settle(&mut rt);
    // Press A: it goes out on a worker and the page waits.
    click(&mut rt, "btn-1");
    assert_eq!(held.started.borrow().len(), 1, "A was sent");
    assert_eq!(
        rt.state.account.pane,
        Pane::Password,
        "nothing is drawn as changed before the answer"
    );

    // Leave (Cancel) and come back: the page tells the truth about the change that is out.
    click(&mut rt, "btn-0");
    assert_ne!(rt.state.account.pane, Pane::Password);
    rt.update(|s, _| super::go(s, "DW-A67"));
    settle(&mut rt);
    assert_eq!(rt.state.account.pane, Pane::Password);
    assert_eq!(
        says(&rt, "field-0-msg"),
        super::forms::CHANGING,
        "the page says a change is still being made"
    );

    // B cannot be typed or sent.
    let before = rt.state.account.form.current.text.clone();
    click(&mut rt, "field-0");
    key(&mut rt, Key::Text("x".into()));
    assert_eq!(rt.state.account.form.current.text, before, "the field takes no typing");
    rt.update(|s, _| {
        let f = &mut s.account.form;
        form::type_in(&mut f.current, BOARD_PASSWORD);
        form::type_in(&mut f.new, B);
        form::type_in(&mut f.again, B);
    });
    settle(&mut rt);
    click(&mut rt, "btn-1");
    key(&mut rt, Key::Enter);
    assert_eq!(held.started.borrow().len(), 1, "B was never sent");
    assert_eq!(rt.state.account.pane, Pane::Password, "no answer yet: still the wait");

    // A's answer lands: it is A's result (its normal path), and nothing says B was saved.
    *held.answer.borrow_mut() = Some(Answered::Done);
    settle(&mut rt);
    assert_eq!(rt.state.account.pane, Pane::Security, "A's Done takes the normal path");
    assert!(rt.state.account.form.waiting.is_none(), "the form is live again");
    assert_eq!(held.started.borrow().len(), 1);
}

/// DW-A58's subtitle is the board's two-line sentence (two lines of the 520 pt column, `set::SUB`), and it names no
/// length of time: how long it can be undone is Beebeeb's, and the date is shown once it is scheduled.
#[test]
fn the_delete_subtitle_is_the_boards_two_lines_and_names_no_length_of_time() {
    let rt = runtime("DW-A58");
    let sub = says(&rt, "set-sub");
    let width = rune::text::advance(&sub, crate::ui::account_set::SUB);
    assert!(
        width > 520.0 && width <= 1040.0,
        "{width} pt: not two lines of the 520 pt column"
    );
    let lower = sub.to_lowercase();
    for words in ["72", "hour", "day"] {
        assert!(!lower.contains(words), "names a length of time: {words}");
    }
}

/// The sidebar of every settings pane is the one `settings_shell::app_sidebar`: the same rows,
/// roles, icons and foot on every pane, and only the selected row's fill tells them apart.
#[test]
fn every_settings_pane_draws_the_same_sidebar() {
    const NAMES: [&str; 10] = [
        "General",
        "Account",
        "Security",
        "Devices and sessions",
        "Notifications",
        "Storage",
        "Backups",
        "Sync and File Explorer",
        "Thumbnails and previews",
        "Bandwidth",
    ];
    let sidebar = |frame: &str| -> (Vec<String>, Vec<String>) {
        let mut state = init();
        assert!(
            super::scene(frame, &mut state) || crate::frames::settings::scene(frame, &mut state),
            "{frame} is a built frame"
        );
        let rt = window(state);
        let mut shape = Vec::new();
        let mut selected = Vec::new();
        for e in rt.elements().into_iter().filter(|e| !e.exiting) {
            let Some(k) = e.key.as_deref() else { continue };
            let labelled = |suffix: &str| {
                k.strip_suffix(suffix)
                    .is_some_and(|l| l == "Back to Drive" || NAMES.contains(&l))
            };
            let side = k == "sidebar"
                || k == "settings-nav"
                || k.starts_with("side-")
                || labelled("-row")
                || labelled("-icon");
            if side {
                shape.push(format!("{k}|{:?}|{:?}", e.role, e.label));
                if k.ends_with("-row") && e.fill.a > 0.0 {
                    selected.push(k.to_string());
                }
            }
        }
        (shape, selected)
    };
    let frames = [
        "DW-0701", "DW-A51", "DW-S01", "DW-A55", "DW-0750", "DW-0712", "DW-0746", "DW-0744", "DW-0785",
    ];
    let (first, _) = sidebar(frames[0]);
    assert!(
        first.iter().any(|k| k.starts_with("Security-row")),
        "the sidebar is there"
    );
    assert!(first.iter().any(|k| k.starts_with("Storage-icon")));
    for frame in frames {
        let (shape, selected) = sidebar(frame);
        assert_eq!(shape, first, "{frame} draws another sidebar");
        assert!(selected.len() <= 1, "{frame} selects {selected:?}");
    }
}

fn focused(rt: &Runtime<State>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

/// The rows of the Security page that open pages are each one control and one Tab stop (the grid kit's row is the
/// control, no second stop inside it); Enter opens the page.
#[test]
fn the_rows_that_open_pages_are_one_tab_stop_each() {
    let mut rt = runtime("DW-S01");
    let stops = tab_stops(&mut rt);
    for row in [
        "row-security-password",
        "row-security-two-factor",
        "row-security-passkeys",
    ] {
        assert_eq!(
            stops.iter().filter(|k| k.as_str() == row).count(),
            1,
            "{row}: one Tab stop: {stops:?}"
        );
        assert!(
            !stops.iter().any(|k| k.starts_with(&format!("{row}-"))),
            "{row}: no second stop inside it: {stops:?}"
        );
    }
    tab_to(&mut rt, "row-security-two-factor");
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.account.pane, Pane::TwoFactor);
}

/// Delete on a device's row asks exactly what its Sign out button asks.
#[test]
fn delete_on_a_device_row_asks_the_same_confirm_as_its_button() {
    let mut rt = runtime("DW-A55");
    tab_to(&mut rt, "dev-0");
    key(&mut rt, Key::Enter);
    let by_button = (
        rt.state.account.dialog.clone(),
        says(&rt, "dlg-title"),
        name(&rt, "btn-0"),
    );
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.account.dialog, None);
    tab_to(&mut rt, "dev-0");
    key(&mut rt, Key::Delete);
    assert_eq!(
        (
            rt.state.account.dialog.clone(),
            says(&rt, "dlg-title"),
            name(&rt, "btn-0")
        ),
        by_button
    );
    assert_eq!(by_button.0, Some(Dialog::SignOutDevice("dev-iphone".into())));
    // Esc: nothing signed out. F2 and the Menu key do nothing on a device row (it has no rename and no menu).
    key(&mut rt, Key::Escape);
    assert_eq!(source(&rt).sessions().len(), 4);
    tab_to(&mut rt, "dev-0");
    key(&mut rt, Key::Function(2));
    key(&mut rt, Key::ContextMenu);
    assert_eq!(rt.state.account.dialog, None);
}
/// Signing a device out removes its row, and the confirm's opener with it: focus lands in the list (the next
/// device's Sign out), never nowhere.
#[test]
fn focus_lands_on_the_list_after_a_sign_out_removes_the_row() {
    let mut rt = runtime("DW-A55");
    tab_to(&mut rt, "dev-0");
    key(&mut rt, Key::Delete);
    tab_to(&mut rt, "btn-0");
    assert_eq!(name(&rt, "btn-0"), "Sign out Anna's iPhone, destructive");
    key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.account.dialog, None);
    assert_eq!(source(&rt).sessions().len(), 3, "the iPhone is signed out");
    assert_eq!(focused(&rt).as_deref(), Some("dev-0"));
    assert!(
        name(&rt, "dev-0").starts_with("Sign out Studio-PC (bb)"),
        "the next device's row"
    );
}
/// A passkey's row: Delete asks to remove it, F2 renames it, the Menu key opens its menu.
#[test]
fn a_passkey_row_takes_delete_f2_and_the_menu_key() {
    let mut rt = runtime("DW-A73");
    tab_to(&mut rt, "row-passkeys-0");
    key(&mut rt, Key::Delete);
    assert!(matches!(rt.state.account.dialog, Some(Dialog::RemovePasskey(_))));
    key(&mut rt, Key::Escape);
    tab_to(&mut rt, "row-passkeys-0");
    key(&mut rt, Key::ContextMenu);
    assert!(matches!(rt.state.account.dialog, Some(Dialog::PasskeyMenu(_))));
    key(&mut rt, Key::Escape);
    tab_to(&mut rt, "row-passkeys-0");
    key(&mut rt, Key::Function(2));
    assert_eq!(rt.state.account.dialog, None);
    assert!(rt.state.account.form.renaming.is_some(), "F2 renames");
}
