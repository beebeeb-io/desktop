//! The Files window's prompt for a Finder that is turned off (`finder_off`): what it says and its one button; that
//! the off state yields it and the on, unknown and signed-out states do not; where it stands among the banners; that
//! its button asks for the place the Settings page's own button asks for; that it goes by itself when the state
//! moves, without a relaunch (the ring of the reconciler's publish makes the window read it again); that no line of
//! it is cut off; and that the status line claims nothing about copies on this Mac while it stands.

use std::sync::{Arc, Mutex};

use beebeeb_engine::finder_setup::driver::FinderSetupView;
use beebeeb_engine::finder_setup::launch_location::LaunchLocation;
use beebeeb_engine::surfaces::phase::{FinderFailureReason, FinderSetup};
use rune::{Env, Key, Runtime};

use super::source::{GlobalSource, ListedAt, Storage};
use super::tests::{find, info, press, runtime_of, settle, tab_to};
use super::{finder_off, BannerKind, GlobalFixture, GlobalStatus, Ui};
use crate::engine_host::finder_prompt;
use crate::shell::redraw;
use crate::{init, State};

fn off() -> GlobalStatus {
    GlobalStatus {
        finder_off: true,
        ..GlobalStatus::default()
    }
}

/// The board's window with this state of the whole window behind it.
fn window(status: GlobalStatus) -> Runtime<State> {
    let mut state = init();
    state.global = Ui::new(Box::new(GlobalFixture::of(status)));
    runtime_of(state)
}

fn shown(status: GlobalStatus) -> Option<BannerKind> {
    Ui::new(Box::new(GlobalFixture::of(status)))
        .banner()
        .map(|(kind, _)| kind)
}

fn view_of(setup: FinderSetup, reason: Option<FinderFailureReason>) -> FinderSetupView {
    let mut view = FinderSetupView::initial(LaunchLocation::Applications);
    view.setup = setup;
    view.reason = reason;
    view
}

/// What is wrong, what it means, the three steps, one button, no cross.
#[test]
fn the_prompt_says_what_is_wrong_what_it_means_and_the_three_steps_with_one_button() {
    let rt = window(off());
    let banner = info(&rt, "banner");
    assert_eq!(banner.role, "status");
    assert_eq!(
        banner.label.as_deref(),
        Some(
            "Beebeeb is turned off in Finder on this Mac. Your files do not show in Finder and are not kept on this \
             Mac. Beebeeb itself still works. 1. Open System Settings \u{203A} General \u{203A} Login Items & \
             Extensions. 2. Under Extensions, press the (i) next to Beebeeb. 3. Switch File Provider on."
        )
    );
    // Each paragraph is a line of its own: the headline with what it means, then one line per step.
    let lines: Vec<String> = (0..4)
        .map(|i| info(&rt, &format!("banner-text-{i}")).text.unwrap_or_default())
        .collect();
    assert_eq!(lines[0], format!("{} {}", finder_off::TITLE, finder_off::MEANING));
    assert_eq!(
        lines[1..].iter().map(String::as_str).collect::<Vec<_>>(),
        finder_off::STEPS.to_vec()
    );
    assert!(find(&rt, "banner-text-4").is_none());
    // One button, in the banner's own style; nothing dismisses it.
    let button = info(&rt, "banner-action");
    assert_eq!(
        (button.role, button.label.as_deref(), button.focusable),
        ("button", Some("Open System Settings"), true)
    );
    let buttons = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "button" && !e.exiting)
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("banner-")))
        .count();
    assert_eq!(buttons, 1, "one button");
    assert!(find(&rt, "banner-dismiss").is_none());
}

/// Words a Mac person reads: no developer word, no Windows word, no apostrophe the neighbours do not use.
#[test]
fn the_words_are_plain_and_name_what_the_macs_screen_says() {
    let all = format!(
        "{} {} {} {}",
        finder_off::TITLE,
        finder_off::MEANING,
        finder_off::STEPS.join(" "),
        finder_off::BUTTON
    );
    for forbidden in [
        "File Provider extension",
        "domain",
        "reconcil",
        "NSFileProvider",
        "daemon",
        "bridge",
        "-2011",
        "Windows",
        " PC",
        "'",
        "\u{2019}",
    ] {
        assert!(!all.contains(forbidden), "{forbidden:?} in: {all}");
    }
    // The names macOS 26 gives (the real-app test, run 1): the pane, the section, the (i) and the switch.
    for name in [
        "System Settings",
        "General",
        "Login Items & Extensions",
        "Extensions",
        "(i)",
        "File Provider",
    ] {
        assert!(all.contains(name), "{name:?} missing: {all}");
    }
    assert_eq!(finder_off::STEPS.len(), 3, "three short steps");
}

/// The off state yields the prompt with its button; the on, unknown (being set up) and signed-out or locked states, and
/// a Finder setup that failed for another reason, do not.
#[test]
fn the_off_state_yields_the_prompt_and_on_unknown_and_signed_out_states_do_not() {
    use FinderFailureReason as R;
    use FinderSetup as S;
    // (state, reason, the window shows Files, the prompt stands)
    let cases = [
        (S::UserDisabled, Some(R::UserDisabled), true, true),
        (S::UserDisabled, None, true, true),
        (S::Failed, Some(R::UserDisabled), true, true),
        (S::Ready, None, true, false),
        (S::Adding, None, true, false),
        (S::Missing, None, true, false),
        (S::Failed, Some(R::Timeout), true, false),
        // A lock keeps the state as it was, and a sign-out takes Finder away: the window shows no Files either way.
        (S::UserDisabled, Some(R::UserDisabled), false, false),
        (S::Ready, None, false, false),
        (S::Missing, None, false, false),
    ];
    for (setup, reason, open, prompts) in cases {
        let status = GlobalStatus {
            finder_off: finder_prompt::turned_off(open, &view_of(setup, reason)),
            ..GlobalStatus::default()
        };
        let what = format!("{setup:?} {reason:?} open={open}");
        assert_eq!(shown(status.clone()) == Some(BannerKind::FinderOff), prompts, "{what}");
        let rt = window(status);
        assert_eq!(find(&rt, "banner").is_some(), prompts, "{what}: the banner");
        assert_eq!(
            find(&rt, "banner-action").and_then(|b| b.label).as_deref(),
            prompts.then_some("Open System Settings"),
            "{what}: the button"
        );
    }
}

/// After what is wrong with the person's files (signed out, the list, storage full, items that did not sync or
/// back up), before the soft warnings (storage almost full, offline); and nothing dismisses it.
#[test]
fn it_stands_after_what_is_wrong_with_the_files_and_before_the_soft_warnings() {
    let mut status = GlobalStatus {
        signed_out: true,
        list_failed: true,
        storage: Some(Storage {
            used_bytes: 1_000,
            quota_bytes: 1_000,
        }),
        sync_problems: 1,
        backup_problems: 1,
        finder_off: true,
        offline: Some(ListedAt {
            day: "today".into(),
            time: "09:12".into(),
        }),
        ..GlobalStatus::default()
    };
    assert_eq!(shown(status.clone()), Some(BannerKind::SignedOut));
    status.signed_out = false;
    assert_eq!(shown(status.clone()), Some(BannerKind::ListFailed));
    status.list_failed = false;
    assert_eq!(shown(status.clone()), Some(BannerKind::StorageFull));
    status.storage = Some(Storage {
        used_bytes: 950,
        quota_bytes: 1_000,
    });
    assert_eq!(shown(status.clone()), Some(BannerKind::SyncProblem));
    status.sync_problems = 0;
    assert_eq!(shown(status.clone()), Some(BannerKind::BackupProblem));
    status.backup_problems = 0;
    assert_eq!(shown(status.clone()), Some(BannerKind::FinderOff));
    status.finder_off = false;
    assert_eq!(shown(status.clone()), Some(BannerKind::StorageAlmostFull));
    status.storage = None;
    assert_eq!(shown(status.clone()), Some(BannerKind::Offline));
    assert!(BannerKind::ORDER.contains(&BannerKind::FinderOff));

    let mut ui = Ui::new(Box::new(GlobalFixture::of(off())));
    assert!(!ui.dismiss(), "nothing dismisses it: it stays until the switch is on");
    assert_eq!(ui.banner().map(|(kind, _)| kind), Some(BannerKind::FinderOff));
    assert!(!BannerKind::FinderOff.dismissible());
}

/// Tab reaches the button, Enter and Space press it, and what is asked is exactly what the Settings page's
/// "Open System Settings" asks: System Settings › General › Login Items & Extensions.
#[test]
fn the_button_asks_for_the_place_the_settings_pages_own_button_asks_for() {
    use crate::frames::settings::{finder, Intent};
    // The Settings page's own press, for comparison.
    let mut settings = init();
    settings.settings.finder.page = None;
    finder::press(&mut settings, finder::Press::OpenSystemSettings);
    let settings_asks = settings.settings.take_intents();
    assert_eq!(settings_asks, vec![Intent::Open("login-items-and-extensions")]);

    for key in [Key::Enter, Key::Text(" ".into())] {
        let mut rt = window(off());
        tab_to(&mut rt, "banner-action");
        press(&mut rt, key.clone());
        assert_eq!(rt.state.settings.take_intents(), settings_asks, "{key:?}");
        assert!(
            rt.state.global.intents.is_empty(),
            "no board frame is asked for: System Settings is not a frame of this app"
        );
        assert!(find(&rt, "banner-action").is_some(), "pressing it does not dismiss it");
    }
    // The shell takes that ask the way it takes the Settings page's: `settings_open_finder` maps this one name to
    // System Settings › Login Items & Extensions (`each_target_asks_the_os_for_its_one_thing`), and nothing here
    // starts a process (`/usr/bin/open` is never compiled on a Mac).
    assert_eq!(finder::OPEN_SYSTEM_SETTINGS, "login-items-and-extensions");
    let own = include_str!("finder_off.rs");
    assert!(!own.contains("Command::new") && !own.contains("/usr/bin/open"));
}

/// The state the window reads, as the engine host reads it: the reconciler's published view through the one rule.
struct FinderSource(Arc<Mutex<FinderSetupView>>);

impl GlobalSource for FinderSource {
    fn status(&self) -> GlobalStatus {
        GlobalStatus {
            finder_off: finder_prompt::turned_off(true, &self.0.lock().unwrap()),
            ..GlobalStatus::default()
        }
    }
    fn check_connection(&mut self) -> bool {
        false
    }
}

/// The person turns the switch on in System Settings: the reconciler reads it (the app coming forward, or its slow
/// read), sets Finder up and publishes; the engine rings the window; the ring finds the window's words moved and
/// draws, and the prompt is gone. No relaunch, no press. Off again, it is back. A ring that moved nothing draws nothing.
#[test]
fn the_prompt_goes_by_itself_when_finder_turns_on_and_comes_back_when_it_turns_off() {
    let published = Arc::new(Mutex::new(view_of(
        FinderSetup::UserDisabled,
        Some(FinderFailureReason::UserDisabled),
    )));
    let mut state = init();
    state.global = Ui::new(Box::new(FinderSource(published.clone())));
    let mut rt = Runtime::new(
        state,
        crate::view,
        (1278.0, 798.0),
        Env {
            system_dark: false,
            scale: 2.0,
        },
    );
    // As the app runs: the shell's poll reads what the views read from the engine.
    rt.poll = Some(crate::shell::host::poll);
    rt.frame(0.0);
    settle(&mut rt, 0.0);
    assert!(
        find(&rt, "banner-action").is_some(),
        "the prompt stands while the switch is off"
    );
    assert!(
        !rt.update_if(redraw::engine_woke),
        "a ring that moved nothing draws nothing"
    );

    // On: the reconciler is setting Finder up (`Adding`), then it is `Ready`.
    *published.lock().unwrap() = view_of(FinderSetup::Adding, None);
    assert!(
        rt.update_if(redraw::engine_woke),
        "the ring after the publish finds the window's words moved, and asks for a frame"
    );
    settle(&mut rt, 10.0);
    assert!(find(&rt, "banner").is_none(), "the prompt is gone, in the same window");
    *published.lock().unwrap() = view_of(FinderSetup::Ready, None);
    assert!(
        !rt.update_if(redraw::engine_woke),
        "Ready after Adding: nothing more to draw"
    );
    assert!(find(&rt, "banner").is_none());

    // The switch is turned off again while the app runs: back.
    *published.lock().unwrap() = view_of(FinderSetup::UserDisabled, Some(FinderFailureReason::UserDisabled));
    assert!(rt.update_if(redraw::engine_woke));
    settle(&mut rt, 20.0);
    assert!(find(&rt, "banner-action").is_some(), "the prompt is back");
}

/// No line of the prompt is cut off, nor runs under the button: each line's box is as tall as its words need at
/// the box's own width, at the window's usual size and at its smallest.
#[test]
fn no_line_of_the_prompt_is_cut_off_at_any_window_size() {
    for size in [(1278.0, 798.0), crate::shell::surfaces::MAIN_MIN_SIZE] {
        let mut state = init();
        state.global = Ui::new(Box::new(GlobalFixture::of(off())));
        let mut rt = Runtime::new(
            state,
            crate::view,
            size,
            Env {
                system_dark: false,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        settle(&mut rt, 0.0);
        let banner = info(&rt, "banner").rect;
        let button = info(&rt, "banner-action").rect;
        for i in 0..4 {
            let line = info(&rt, &format!("banner-text-{i}"));
            let words = line.text.clone().unwrap_or_default();
            let [x, _, w, h] = line.rect;
            let (_, needed) = rune::text::measure(&words, &[], crate::ui::banner::TEXT, Some(w));
            assert!(
                h + 0.5 >= needed,
                "{size:?}: line {i} is cut off ({h} pt tall, {needed} pt needed at {w} pt wide): {words}"
            );
            assert!(x + w <= button[0] + 0.5, "{size:?}: line {i} runs under the button");
            assert!(
                x + w <= banner[0] + banner[2] + 0.5,
                "{size:?}: line {i} runs out of the banner"
            );
        }
    }
}

/// While it stands, the status line says nothing of how many files are "on this Mac", "available offline" or "online
/// only": Finder is the source of those marks and it is off. Its sync words are another item's.
#[test]
fn the_status_line_claims_no_copies_on_this_mac_while_finder_is_off() {
    let rt = window(off());
    let details = info(&rt, "status-details").text.unwrap_or_default();
    assert_eq!(details, finder_off::STATUS_WORDS);
    for claim in ["on this", "available offline", "online only"] {
        assert!(!details.contains(claim), "{claim:?} in: {details}");
    }
    // Finder not turned off: the counts are the window's own, as before.
    let rt = window(GlobalStatus::default());
    let details = info(&rt, "status-details").text.unwrap_or_default();
    assert!(
        details.contains("available offline") && details.contains("online only"),
        "{details}"
    );
}
