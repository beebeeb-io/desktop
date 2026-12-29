//! Beebeeb in Finder (dm-18): the copy is the design's "exact strings", every state offers its own buttons, and a
//! press reaches the right place. The page reads a fixed answer here: nothing reaches the reconciler.

use super::*;
use crate::{init, view, State};
use rune::{Env, Runtime};

fn page(setup: FinderSetup, reason: Option<FinderFailureReason>) -> Page {
    use beebeeb_engine::finder_setup::launch_location::LaunchLocation;
    let mut view = FinderSetupView::initial(LaunchLocation::Applications);
    view.setup = setup;
    view.reason = reason;
    Page {
        view,
        sync_paused: false,
        kept: None,
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only macOS calls it
fn runtime(scene: &str) -> Runtime<State> {
    let mut state = init();
    assert!(super::super::scene(scene, &mut state), "{scene} is built");
    let mut rt = Runtime::new(
        state,
        view,
        (958.0, 998.0),
        Env {
            system_dark: false,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
    rt
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only macOS calls it
fn has(rt: &Runtime<State>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

/// The words of design/desktop-settings-2026-12 (index.md "New wording"): the Repair question and the notices.
#[test]
fn the_copy_is_the_designs_exact_strings() {
    assert_eq!(REPAIR_TITLE, "Repair Beebeeb in Finder?");
    assert_eq!(
        REPAIR_BODY,
        "Beebeeb removes its Finder location, then adds it back. Files waiting to upload are kept."
    );
    assert_eq!(ADDING, "Adding Beebeeb to Finder…");
    assert_eq!(KEPT_TITLE, "Files kept on this Mac");
    assert_eq!(TURN_OFF_FAILED, "Couldn’t turn off Beebeeb in Finder");
    assert_eq!(Press::OpenSystemSettings.label(), "Open System Settings");
    assert_eq!(Press::CopyDetails.label(), "Copy details");
    assert_eq!(Press::KeptDismiss.label(), "Dismiss");
}

#[test]
fn every_state_offers_its_own_buttons() {
    use FinderFailureReason as R;
    use FinderSetup as S;
    let cases = [
        (S::Adding, None, vec![]),
        (S::Ready, None, vec![Press::OpenInFinder, Press::Repair, Press::TurnOff]),
        (S::UserDisabled, Some(R::UserDisabled), vec![Press::OpenSystemSettings]),
        (S::Missing, None, vec![Press::TurnOn]),
        (S::Missing, Some(R::NotInApplications), vec![Press::ShowApp]),
        (S::Failed, Some(R::Timeout), vec![Press::TryAgain]),
        (S::Failed, Some(R::ExtensionLoading), vec![Press::TryAgain]),
        (S::Failed, Some(R::Unknown), vec![Press::TryAgain]),
        (S::Failed, None, vec![Press::TryAgain]),
        (S::Failed, Some(R::FolderTaken), vec![Press::CopyDetails]),
        (S::Failed, Some(R::Signing), vec![Press::CopyDetails]),
        (S::Failed, Some(R::NotInApplications), vec![Press::ShowApp]),
        (S::Failed, Some(R::UserDisabled), vec![Press::OpenSystemSettings]),
    ];
    for (setup, reason, want) in cases {
        assert_eq!(page(setup, reason).buttons(), want, "{setup:?} {reason:?}");
    }
}

#[test]
fn a_failure_says_one_sentence_per_reason() {
    for reason in FinderFailureReason::ALL {
        let words = failure_sentence(Some(reason));
        assert!(words.ends_with('.'), "{reason:?}");
        assert!(!words.contains('\''), "typographic apostrophes only: {words}");
    }
    assert_eq!(
        page(FinderSetup::Failed, Some(FinderFailureReason::Timeout)).says(),
        "macOS didn’t finish adding Beebeeb to Finder."
    );
}

#[test]
fn sync_is_paused_while_the_extension_is_turned_off() {
    assert!(page(FinderSetup::UserDisabled, Some(FinderFailureReason::UserDisabled)).sync_is_paused());
    assert!(!page(FinderSetup::Ready, None).sync_is_paused());
    let mut paused = page(FinderSetup::Ready, None);
    paused.sync_paused = true;
    assert!(paused.sync_is_paused());
}

#[test]
fn presses_are_recorded_and_repair_asks_first() {
    let mut s = init();
    assert!(super::super::scene("DM-18-ready", &mut s));
    press(&mut s, Press::Repair);
    assert_eq!(s.settings.dialog, Some(Dialog::Repair));
    assert!(
        s.settings.finder.pressed.is_empty(),
        "the question comes before the repair"
    );
    press(&mut s, Press::RepairNow);
    assert_eq!(s.settings.dialog, None);
    press(&mut s, Press::TurnOff);
    press(&mut s, Press::OpenSystemSettings);
    assert_eq!(
        s.settings.finder.pressed,
        vec![Press::RepairNow, Press::TurnOff, Press::OpenSystemSettings]
    );
}

#[test]
fn the_live_presses_reach_the_shell_or_the_reconciler() {
    let mut s = init();
    s.settings.finder.page = None;
    press(&mut s, Press::OpenSystemSettings);
    press(&mut s, Press::ShowApp);
    let intents = s.settings.take_intents();
    assert_eq!(
        intents,
        vec![
            Intent::Open("login-items-and-extensions"),
            Intent::Open("finder-show-app")
        ]
    );
}

/// Only macOS wires the Finder rows (`SettingsUi::wired`); elsewhere every scene is the placeholder. Each Finder state
/// is rows and notices on the one Sync and Finder page: the sync card first, Finder's rows, Restart syncing always,
/// Repair and Turn off only while Beebeeb is in Finder, and no page of its own.
#[cfg(target_os = "macos")]
#[test]
fn each_scene_draws_its_rows() {
    for (scene, repair, turn_off, notice) in [
        ("A-finder-adding", false, false, None),
        ("A-sync", true, true, None),
        ("A-finder-blocked", false, false, None),
        ("A-finder-disk-image", false, false, None),
        ("A-finder-failed", false, false, Some("notice-sync-failed")),
        ("A-finder-off", false, false, None),
        ("A-finder-kept", false, false, Some("notice-sync-kept")),
        (
            "A-finder-turn-off-failed",
            true,
            true,
            Some("notice-sync-turn-off-failed"),
        ),
    ] {
        let rt = runtime(scene);
        assert!(has(&rt, "summary-sync"), "{scene} draws the sync card");
        assert!(has(&rt, "row-sync-finder"), "{scene} draws the Finder row");
        assert!(has(&rt, "row-sync-restart"), "{scene} draws Restart syncing");
        assert_eq!(has(&rt, "row-sync-repair"), repair, "{scene}: Repair");
        assert_eq!(
            has(&rt, super::super::sync::TURN_OFF_ROW),
            turn_off,
            "{scene}: Turn off"
        );
        if let Some(key) = notice {
            assert!(has(&rt, key), "{scene} draws {key}");
        }
    }
    assert!(has(&runtime("A-sync-repair"), "dlg"), "the Repair question is a dialog");
    assert!(
        has(&runtime("A-sync-restart"), "dlg"),
        "the Restart question is a dialog"
    );
}

/// What `kept_here` is given: one folder with files that were not sent.
#[cfg(target_os = "macos")]
struct OneFolder(crate::frames::this_pc::found_while_paused::Card, Vec<super::super::kept_here::KeptFolder>);

#[cfg(target_os = "macos")]
impl super::super::kept_here::Here for OneFolder {
    fn card(&self) -> &crate::frames::this_pc::found_while_paused::Card {
        &self.0
    }
    fn folders(&self) -> &[super::super::kept_here::KeptFolder] {
        &self.1
    }
    fn opened(&mut self) {}
    fn press(&mut self, _: crate::frames::this_pc::found_while_paused::Action) {}
    fn show(&mut self, _: &super::super::kept_here::KeptFolder) {}
    fn dismiss(&mut self, _: &super::super::kept_here::KeptFolder) {}
    fn pump(&mut self) -> super::super::kept_here::Pumped {
        super::super::kept_here::Pumped::default()
    }
}

/// A folder with files that were not sent has its own line beside the one of macOS, with the same two buttons.
#[cfg(target_os = "macos")]
#[test]
fn the_folder_of_unsent_changes_has_its_own_line() {
    use super::super::kept_here::{KeptFolder, Which};
    let mut state = init();
    assert!(super::super::scene("A-finder-kept", &mut state));
    let folder = "/Users/x/Changes not sent/today".to_string();
    state.settings.pages.sync.here.source = Some(Box::new(OneFolder(
        Default::default(),
        vec![KeptFolder {
            which: Which::Unsent,
            folder,
        }],
    )));
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (958.0, 998.0), env);
    rt.frame(0.0);
    for key in [
        "notice-sync-kept",
        "notice-sync-kept-0",
        "notice-sync-kept-0-show",
        "notice-sync-kept-0-dismiss",
    ] {
        assert!(has(&rt, key), "{key}");
    }
}

/// Repair… and Restart syncing… share `Dialog::Repair`; the page's own slot tells them apart.
#[test]
fn repair_and_restart_are_different_questions() {
    let mut s = init();
    assert!(super::super::scene("A-sync-restart", &mut s));
    assert!(s.settings.pages.sync.restart);
    assert!(super::super::scene("A-sync-repair", &mut s));
    assert!(!s.settings.pages.sync.restart);
    assert_eq!(s.settings.dialog, Some(Dialog::Repair));
}
