//! The refusal modal (Q3 of the sync-start contract, §8 S1): its words per refusal, that it opens once per refused
//! attempt and only while the gate is Ready, and that its "Try again" asks for one start. On the fixture engine, in a
//! Rune runtime: no window, no OS, no engine.

use std::sync::Arc;

use rune::{Env, Runtime};

use super::*;
use crate::shell::actions::{FixtureCall, FixtureEngine};
use crate::shell::app::{Dialog, GateState};
use crate::shell::host::{Shell, poll};
use crate::shell::platform::fake::FakePlatform;
use crate::shell::{registry, state};

const PRODUCT: &str = "Beebeeb Test";
const FOLDER: &str = "Beebeeb Test";

const MAC: bool = cfg!(target_os = "macos");

fn off(attempt: u64, kind: Refused) -> SyncOff {
    SyncOff {
        attempt,
        kind,
        folder: Some(FOLDER.into()),
        in_place: None,
        unreadable: UnreadableFiles::default(),
    }
}

/// The card about `n` files that can't be read.
fn unreadable(attempt: u64, n: usize) -> SyncOff {
    let mut off = off(attempt, Refused::OtherAccountsFilesUnreadable);
    off.unreadable.names = (1..=n).map(|n| format!("Invented {n}.txt")).collect();
    off.unreadable.other_files = true;
    off
}

/// The files that can't be read are named, three at most; going on is a press of its own, and says what it costs. No name
/// is in what a log could print.
#[test]
fn files_that_cannot_be_read_are_named_and_going_on_is_asked() {
    let here = beebeeb_engine::device_word!();
    let one = words(&unreadable(1, 1), PRODUCT);
    assert_eq!(one.title, "1 file can\u{2019}t be read");
    assert_eq!(
        one.happened,
        format!(
            "The account that was signed in before on {here} has changes that were never sent. Beebeeb Test can\u{2019}t \
             read \u{201c}Invented 1.txt\u{201d}. Nothing was copied, uploaded or deleted."
        )
    );
    assert_eq!(
        one.fix,
        format!(
            "If you go on, the other files are copied to a new folder in \u{201c}Changes not sent\u{201d} on {here}, and \
             sync starts. The changes in \u{201c}Invented 1.txt\u{201d} may be lost. You can also close this and sign in \
             to that account again first."
        )
    );
    let mut alone = unreadable(1, 1);
    alone.unreadable.other_files = false;
    let alone = words(&alone, PRODUCT).fix;
    assert!(alone.starts_with("If you go on, sync starts. The changes in"), "{alone}");
    let many = words(&unreadable(1, 5), PRODUCT);
    assert_eq!(many.title, "5 files can\u{2019}t be read");
    let listed = "\u{201c}Invented 1.txt\u{201d}, \u{201c}Invented 2.txt\u{201d}, \u{201c}Invented 3.txt\u{201d} and 2 more";
    assert!(many.happened.contains(listed) && many.fix.contains(listed), "{} {}", many.happened, many.fix);
    assert!(words(&unreadable(1, 2), PRODUCT).fix.contains("1.txt\u{201d} and \u{201c}Invented 2"));
    assert!(!format!("{:?}", unreadable(1, 2)).contains("Invented"));

    let engine = Arc::new(FixtureEngine::ready());
    let mut rt = runtime(engine.clone());
    let asked = |engine: &FixtureEngine| engine.calls().iter().filter(|c| **c == FixtureCall::KeepTheRest).count();
    engine.set_sync_refusal(Some(unreadable(1, 1)));
    frames(&mut rt, 2);
    assert!(open(&rt));
    press(&mut rt, "Close");
    assert_eq!(asked(&engine), 0, "Close goes on with nothing");
    engine.set_sync_refusal(Some(unreadable(2, 1)));
    frames(&mut rt, 2);
    press(&mut rt, "Go on anyway");
    assert!(!open(&rt), "the modal closed");
    assert_eq!(asked(&engine), 1, "the engine was asked once");
    for (attempt, key) in [(3, rune::Key::Enter), (4, rune::Key::Escape)] {
        engine.set_sync_refusal(Some(unreadable(attempt, 1)));
        frames(&mut rt, 2);
        assert!(open(&rt));
        rt.key(rune::KeyEvent { key, mods: Default::default() });
        frames(&mut rt, 2);
        assert!(!open(&rt), "{attempt}: it closed");
        assert_eq!(asked(&engine), 1, "{attempt}: nothing went on");
    }
}

/// Every kind has its own title and its own sentence, names the folder by its name and never a path, and offers the
/// fix this build has: "Try again" where a retry can work, and for the two kinds
/// with no fix only "Close" and a plain sentence that there is none.
#[test]
fn each_refusal_says_what_happened_and_offers_a_fix_only_where_one_exists() {
    let all: Vec<Words> = Refused::ALL.iter().map(|kind| words(&off(1, *kind), PRODUCT)).collect();
    let mut titles: Vec<&str> = all.iter().map(|w| w.title.as_str()).collect();
    let mut sentences: Vec<&str> = all.iter().map(|w| w.happened.as_str()).collect();
    titles.sort();
    titles.dedup();
    sentences.sort();
    sentences.dedup();
    assert_eq!(
        (titles.len(), sentences.len()),
        (18, 18),
        "one title and one sentence per kind"
    );
    for (kind, words) in Refused::ALL.iter().zip(&all) {
        for text in [&words.title, &words.happened, &words.fix] {
            assert!(
                !text.contains('/') && !text.contains('\\'),
                "{kind:?} names a path: {text}"
            );
            assert!(!text.is_empty());
        }
        assert_eq!(
            words.actions.last(),
            Some(&Action::Close),
            "{kind:?}: Close is the way out"
        );
        let expected: &[Action] = match kind {
            Refused::OtherAccountsData if MAC => &[Action::TryAgain, Action::Close],
            Refused::OtherAccountsData | Refused::IdentityUnknown => &[Action::Close],
            Refused::StopUnconfirmed => &[Action::Quit, Action::Close],
            Refused::UnsentFileOfAnotherAccount => &[Action::TryAgain, Action::DiscardAndSwitch, Action::Close],
            Refused::OtherAccountsChangesNotKept => &[Action::KeepAside, Action::Close],
            Refused::OtherAccountsFilesUnreadable => &[Action::KeepTheRest, Action::Close],
            Refused::LeftoverFilesOfAnotherAccount if MAC => &[Action::KeepAside, Action::Close],
            Refused::LeftoverFilesOfAnotherAccount => &[Action::KeepAside, Action::DiscardAndSwitch, Action::Close],
            Refused::FilesFoundInFolder => &[Action::KeepAside, Action::ChooseAnotherFolder, Action::Close],
            Refused::LostFolderKept { .. } | Refused::KeptByFinder => &[Action::ShowKept, Action::Close],
            Refused::FolderMissing | Refused::LostFolderNotKept => &[
                Action::MakeNewFolder,
                Action::ChooseAnotherFolder,
                Action::TryAgain,
                Action::Close,
            ],
            _ => &[Action::TryAgain, Action::Close],
        };
        assert_eq!(words.actions, expected, "{kind:?}");
        let no_fix = words.fix.contains("no fix");
        assert_eq!(no_fix, words.actions == [Action::Close], "{kind:?}: {}", words.fix);
        // A Mac is never called a PC. The three kinds left out are answers only Windows gives.
        let of_windows = matches!(
            kind,
            Refused::RegistrationFailed { .. } | Refused::FolderOfAnotherProvider | Refused::FolderUnreadable
        );
        if MAC && !of_windows {
            for text in [&words.title, &words.happened, &words.fix] {
                assert!(!text.contains("PC") && !text.contains("Windows"), "{kind:?}: {text}");
            }
        }
    }
    // The folder by its name where the kind is about the folder; the code Windows gave.
    let another = words(&off(1, Refused::FolderOfAnotherProvider), PRODUCT);
    assert!(
        another.happened.contains("\u{201c}Beebeeb Test\u{201d}"),
        "{}",
        another.happened
    );
    let failed = words(
        &off(
            1,
            Refused::RegistrationFailed {
                code: Some(0x8007_017C_u32 as i32),
            },
        ),
        PRODUCT,
    );
    assert!(failed.happened.contains("(error 0x8007017C)"), "{}", failed.happened);
    let no_code = words(&off(1, Refused::RegistrationFailed { code: None }), PRODUCT);
    assert!(!no_code.happened.contains("error"), "{}", no_code.happened);
    let unnamed = SyncOff {
        folder: None,
        ..off(1, Refused::FolderMissing)
    };
    assert!(words(&unnamed, PRODUCT).happened.contains("the sync folder"));
}

/// win-35: a lost sync folder is no dead end. The modal offers a new folder at the old place and another folder, and
/// its words no longer say that sync does not start in a new, empty folder (it does, when the person asks).
#[test]
fn a_lost_sync_folder_offers_a_new_folder_and_another_and_the_words_match() {
    let w = words(&off(1, Refused::FolderMissing), PRODUCT);
    assert!(w.actions.contains(&Action::MakeNewFolder) && w.actions.contains(&Action::ChooseAnotherFolder));
    let all = format!("{} {}", w.happened, w.fix);
    assert!(!all.contains("doesn\u{2019}t start again"), "{all}");
    assert!(all.contains("new folder") && all.contains("choose another"), "{all}");
    assert_eq!(Action::MakeNewFolder.label(), "Make a new folder");
}

/// Row fx-stop-words (mutant SW-R: the sentence says "restarts" again): a start refused while a stopped proof still
/// holds its client is not a restart case, it clears by itself, so the words say it is still finishing and to try
/// again in a moment, and the button is Try again. An engine stop that was never confirmed keeps "quit and reopen".
#[test]
fn a_finishing_stop_says_try_again_and_an_unconfirmed_engine_stop_keeps_quit_and_reopen() {
    let kept = words(&off(1, Refused::StopUnconfirmed), PRODUCT);
    assert_eq!(kept.title, "Quit and reopen Beebeeb Test");
    assert!(kept.happened.contains("restarts"), "{}", kept.happened);
    assert_eq!(kept.actions, [Action::Quit, Action::Close]);
    let w = words(&off(1, Refused::StopFinishing), PRODUCT);
    assert_eq!(w.title, "Sync is still finishing");
    assert!(w.happened.contains("hasn\u{2019}t finished yet"), "{}", w.happened);
    assert_eq!(w.fix, "Try again in a moment.");
    for text in [&w.title, &w.happened, &w.fix] {
        assert!(!text.to_lowercase().contains("restart"), "{text}");
        assert!(!text.to_lowercase().contains("reopen"), "{text}");
    }
    assert_eq!(w.actions, [Action::TryAgain, Action::Close]);
}

const ENV: Env = Env {
    system_dark: false,
    scale: 2.0,
};

fn runtime(engine: Arc<FixtureEngine>) -> Runtime<State> {
    let shell = Shell::fixture_on(engine, Arc::new(FakePlatform::default()));
    let mut rt = Runtime::new(state::init_with(shell), registry::view, (1280.0, 800.0), ENV);
    rt.poll = Some(poll);
    rt.frame(0.0);
    rt
}

fn frames(rt: &mut Runtime<State>, count: usize) {
    for _ in 0..count {
        rt.frame(0.016);
    }
    rt.settle_all();
    rt.frame(0.016);
}

fn open(rt: &Runtime<State>) -> bool {
    rt.state.shell.app.dialog() == Some(&Dialog::SyncOff)
}

fn press(rt: &mut Runtime<State>, label: &str) {
    let button = rt
        .elements()
        .into_iter()
        .find(|e| e.role == "button" && !e.inert && e.label.as_deref() == Some(label))
        .unwrap_or_else(|| panic!("no button {label} on the card"));
    let r = button.rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    frames(rt, 2);
}

/// One refused attempt, seen on 5 polls, opens the modal once; closed, it stays closed; the next refused attempt
/// opens it once more; an attempt refused while the gate is closed never opens it, also once the gate opens again.
#[test]
fn the_refusal_modal_opens_once_per_refused_attempt() {
    let engine = Arc::new(FixtureEngine::ready());
    let mut rt = runtime(engine.clone());
    engine.set_sync_refusal(Some(off(1, Refused::FolderOfAnotherProvider)));
    frames(&mut rt, 5);
    assert!(open(&rt));
    assert_eq!(rt.state.shell.sync_off_opened(), 1);
    assert!(rt.find("sync-off").is_some(), "the card is drawn");
    press(&mut rt, "Close");
    frames(&mut rt, 5);
    assert!(!open(&rt), "closed, it stays closed");
    assert_eq!(rt.state.shell.sync_off_opened(), 1);

    engine.set_sync_refusal(Some(off(2, Refused::FolderOfAnotherProvider)));
    frames(&mut rt, 5);
    assert!(open(&rt), "the next refused attempt");
    assert_eq!(rt.state.shell.sync_off_opened(), 2);
    press(&mut rt, "Close");

    engine.set_gate(GateState::Locked);
    frames(&mut rt, 2);
    engine.set_sync_refusal(Some(off(3, Refused::Other)));
    frames(&mut rt, 5);
    engine.set_gate(GateState::Ready);
    frames(&mut rt, 5);
    assert!(!open(&rt), "a refusal while the gate was closed is never shown");
    assert_eq!(rt.state.shell.sync_off_opened(), 2);
}

/// "Try again" closes the modal and asks for exactly one start; "Close" asks for none; a kind a new start does not
/// help has no "Try again" on its card.
#[test]
fn the_modals_try_again_asks_for_one_start() {
    let engine = Arc::new(FixtureEngine::ready());
    let mut rt = runtime(engine.clone());
    engine.set_sync_refusal(Some(off(1, Refused::RegistrationFailed { code: Some(5) })));
    frames(&mut rt, 2);
    assert!(open(&rt));
    let starts = |engine: &FixtureEngine| engine.calls().iter().filter(|c| **c == FixtureCall::StartSync).count();
    assert_eq!(starts(&engine), 0);
    press(&mut rt, "Try again");
    assert!(!open(&rt), "the modal closed");
    assert_eq!(starts(&engine), 1, "one start was asked for");

    engine.set_sync_refusal(Some(off(2, Refused::OtherAccountsData)));
    frames(&mut rt, 2);
    assert!(open(&rt));
    let labels: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "button" && !e.inert)
        .filter_map(|e| e.label)
        .collect();
    // A Mac can take the location in Finder along at the next try; a sync folder of another account stays in the way.
    assert!(
        labels.iter().any(|l| l == "Close")
            && labels.iter().any(|l| l == "Try again") == cfg!(target_os = "macos"),
        "{labels:?}"
    );
    press(&mut rt, "Close");
    assert_eq!(starts(&engine), 1, "Close asks for nothing");
}

/// A Mac's question about another account's unsent changes: what becomes of them, and that some cannot be kept.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_offers_to_keep_the_other_accounts_unsent_changes_or_to_close() {
    let w = words(&off(1, Refused::LeftoverFilesOfAnotherAccount), PRODUCT);
    assert_eq!(w.actions, [Action::KeepAside, Action::Close]);
    assert!(w.fix.contains("\u{201c}Changes not sent\u{201d}"), "{}", w.fix);
    assert!(w.fix.contains("can\u{2019}t be kept"), "{}", w.fix);
    assert!(!w.fix.contains("next to the sync folder"), "{}", w.fix);
}

/// What the card says of kept files that may be damaged: where they are and how to tell them, and the folder's button.
#[test]
fn files_that_may_be_damaged_are_named_apart() {
    let kept = |files, damaged| {
        let kind = Refused::LostFolderKept {
            files,
            others: 0,
            sealed: 0,
            damaged,
            in_place: 0,
            of_another_account: true,
        };
        words(&off(1, kind), PRODUCT)
    };
    let alone = kept(0, 1);
    assert_eq!(alone.actions, [Action::ShowKept, Action::Close]);
    assert!(alone.happened.contains("1 file may be damaged. It is in a new folder in"), "{}", alone.happened);
    let more = kept(2, 3);
    assert!(more.happened.contains("3 files may be damaged. They are in the same folder"), "{}", more.happened);
    assert!(!kept(1, 0).happened.contains("damaged"));
}

/// The card says in which folder a file stays that could be neither read nor moved, also when nothing else was kept.
#[test]
fn a_file_that_stays_where_it_is_is_told_with_its_folder() {
    let w = words(&kept_scene(0, 0, 1), PRODUCT);
    assert!(w.happened.contains("1 file can\u{2019}t be read. It stays on"), "{}", w.happened);
    assert!(w.happened.contains("in the folder \u{201c}finder-writes\u{201d}."), "{}", w.happened);
    assert_eq!(w.actions, [Action::ShowKept, Action::Close]);
    assert!(!words(&kept_scene(2, 1, 0), PRODUCT).happened.contains("stay"));
}

/// dc-RC-b, the red test (the Windows test machine, RC1: "no fix in this version", Close only): files the previous account left offer
/// both answers, "Keep them aside" first, and never the sentence that there is no fix. "Keep them aside" asks the
/// engine once and closes the modal; "Close" asks for nothing, so nothing moves without the person's choice.
#[cfg(not(target_os = "macos"))]
#[test]
fn leftover_files_offer_keep_aside_and_discard_and_keep_aside_asks_the_engine_once() {
    let w = words(&off(1, Refused::LeftoverFilesOfAnotherAccount), PRODUCT);
    assert_eq!(w.actions, [Action::KeepAside, Action::DiscardAndSwitch, Action::Close]);
    assert!(!w.fix.contains("no fix"), "{}", w.fix);
    assert!(w.fix.contains("\u{201c}Beebeeb files from\u{201d}"), "{}", w.fix);
    assert!(w.fix.contains("next to the sync folder"), "{}", w.fix);
    assert!(w.happened.contains("Nothing was uploaded or deleted"), "{}", w.happened);

    let engine = Arc::new(FixtureEngine::ready());
    let mut rt = runtime(engine.clone());
    let asked = |engine: &FixtureEngine| engine.calls().iter().filter(|c| **c == FixtureCall::KeepAside).count();
    engine.set_sync_refusal(Some(off(1, Refused::LeftoverFilesOfAnotherAccount)));
    frames(&mut rt, 2);
    assert!(open(&rt));
    let labels: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "button" && !e.inert)
        .filter_map(|e| e.label)
        .collect();
    for label in ["Keep them aside", "Discard and switch", "Close"] {
        assert!(
            labels.iter().any(|l| l == label),
            "{label} is not on the card: {labels:?}"
        );
    }
    press(&mut rt, "Close");
    assert_eq!(asked(&engine), 0, "Close moves nothing");

    engine.set_sync_refusal(Some(off(2, Refused::LeftoverFilesOfAnotherAccount)));
    frames(&mut rt, 2);
    assert!(open(&rt));
    press(&mut rt, "Keep them aside");
    assert!(!open(&rt), "the modal closed");
    assert_eq!(asked(&engine), 1, "the engine was asked once");
}

/// dc-175 (the Windows test machine): "Discard and switch" when the engine offers nothing to discard (the previous account left only
/// empty folders) is a plain start that closes the modal, never a press that does nothing.
#[cfg(not(target_os = "macos"))] // a Mac has no discard here
#[test]
fn discard_with_nothing_to_discard_starts_instead_of_doing_nothing() {
    let engine = Arc::new(FixtureEngine::ready());
    let mut rt = runtime(engine.clone());
    let starts = |engine: &FixtureEngine| engine.calls().iter().filter(|c| **c == FixtureCall::StartSync).count();
    engine.set_sync_refusal(Some(off(1, Refused::LeftoverFilesOfAnotherAccount)));
    frames(&mut rt, 2);
    assert!(open(&rt));

    press(&mut rt, "Discard and switch");

    assert!(!open(&rt), "the modal closed");
    assert_eq!(starts(&engine), 1, "one start was asked for");
}
