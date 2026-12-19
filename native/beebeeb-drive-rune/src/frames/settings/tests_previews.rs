//! Tests of Thumbnails and previews (DW-0744), its confirm (DW-0744b) and the compare view
//! (DW-0745): every drawn control does what the board says, on the fixture's content.
//!
//! Input is scripted: keys and presses go through Rune's `Runtime`, as a person's would.

use super::drive::{BoardDrive, DriveSettings, Insights, Kept, Storage, SyncPane};
use super::previews::{CompareMode, Field, PhotoPreviews, PreviewFormat, PreviewSize, NOT_MEASURED, REBUILDING};
use super::{Dialog, Intent, Pane};
use crate::shell::app::{Screen, SettingsPane};
use crate::shell::host;
use crate::{init, view, State};
use rune::{Env, Key, KeyEvent, Mods, Runtime};

fn start(state: State) -> Runtime<State> {
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (958.0, 998.0), env);
    rt.on_key = Some(host::on_key);
    rt.poll = Some(host::poll);
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn runtime(frame: &str) -> Runtime<State> {
    let mut state = init();
    assert!(super::scene(frame, &mut state), "{frame} is a built frame");
    start(state)
}

fn settle(rt: &mut Runtime<State>) {
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
}

fn find(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn text(rt: &Runtime<State>, key: &str) -> String {
    find(rt, key)
        .unwrap_or_else(|| panic!("no element keyed {key}"))
        .text
        .unwrap_or_default()
}

fn key(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

fn focused(rt: &Runtime<State>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

fn tab_to(rt: &mut Runtime<State>, target: &str) {
    for _ in 0..80 {
        key(rt, Key::Tab);
        if focused(rt).as_deref() == Some(target) {
            return;
        }
    }
    // A roving group is one Tab stop: its other members take arrows.
    for _ in 0..80 {
        key(rt, Key::Tab);
        for arrow in [Key::Right, Key::Down, Key::Up] {
            for _ in 0..12 {
                key(rt, arrow.clone());
                if focused(rt).as_deref() == Some(target) {
                    return;
                }
            }
        }
    }
    panic!("Tab never reaches {target}");
}

fn press(rt: &mut Runtime<State>, target: &str) {
    tab_to(rt, target);
    key(rt, Key::Enter);
}

fn stored(rt: &Runtime<State>) -> (PreviewSize, PreviewFormat, bool) {
    match rt.state.settings.drive.photo_previews() {
        PhotoPreviews::Ready(p) => (p.size, p.format, p.on),
        _ => panic!("the fixture answers"),
    }
}

fn says(rt: &Runtime<State>, words: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains(words)))
}

#[test]
fn the_sidebar_opens_thumbnails_and_previews_as_the_scene_draws_it() {
    let mut rt = runtime("DW-0712");
    // A sub-page of Storage now: reached by its route, as a link from Storage does.
    rt.update(|s, _| {
        crate::shell::host::dispatch(
            s,
            crate::shell::app::Event::OpenSettings(SettingsPane::ThumbnailsAndPreviews),
        );
    });
    settle(&mut rt);
    assert_eq!(
        rt.state.shell.app.screen(),
        Screen::Settings(SettingsPane::ThumbnailsAndPreviews)
    );
    assert_eq!(rt.state.settings.pane, Pane::Previews);
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(text(&rt, "set-title"), "Thumbnails and previews");
    assert_eq!(text(&rt, "summary-previews-sample-title"), "4K HEIC \u{b7} 1.0 MB");
    assert_eq!(text(&rt, "summary-previews-sample-line"), "The original is 30.9 MB");
    assert_eq!(text(&rt, "row-previews-uses-previews-value"), "2.4 GB");
    assert_eq!(
        text(&rt, "row-previews-saved-desc"),
        "3.1 GB. They download again when you open a photo"
    );
    assert_eq!(text(&rt, "row-previews-limit-desc"), "20 GB. All 2,431 photos fit");
    let scene = runtime("DW-0744");
    assert_eq!(scene.state.shell.app.screen(), rt.state.shell.app.screen());
    assert_eq!(scene.state.settings.pane, rt.state.settings.pane);
    assert_eq!(scene.state.settings.dialog, rt.state.settings.dialog);
}

#[test]
fn every_scene_of_the_page_is_built() {
    for name in [
        "A-previews",
        "A-previews-960",
        "A-previews-full",
        "A-previews-off",
        "A-previews-change",
        "A-previews-apply",
        "A-previews-compare",
        "A-previews-compare-960",
        "A-previews-limit",
        "A-previews-cleared",
        "A-previews-making",
        "A-previews-loading",
        "A-previews-error",
    ] {
        let rt = runtime(name);
        assert!(find(&rt, "set-title").is_some(), "{name} draws the page");
    }
}

fn rect(rt: &Runtime<State>, key: &str) -> [f32; 4] {
    find(rt, key).unwrap_or_else(|| panic!("no element keyed {key}")).rect
}

/// The grid, measured on the rendered page: every row's end ends at -16 of its row, rows are 52 high with a description
/// and 44 without, and the column is at most 720 wide and centred in the page.
#[test]
fn the_rows_sit_on_the_grid() {
    let rt = runtime("A-previews");
    let col = rect(&rt, "set-col");
    let main = rect(&rt, "set-main");
    assert!(col[2] <= 720.01, "column {}", col[2]);
    assert!(
        ((col[0] + col[2] / 2.0) - (main[0] + main[2] / 2.0)).abs() < 1.0,
        "centred"
    );
    for (row, high) in [
        ("row-previews-on", 52.0),
        ("row-previews-size", 44.0),
        ("row-previews-format", 52.0),
        ("row-previews-uses-previews", 44.0),
        ("row-previews-saved", 52.0),
        ("row-previews-limit", 52.0),
        ("row-previews-rebuild", 52.0),
        ("row-previews-missing", 52.0),
    ] {
        let r = rect(&rt, row);
        let end = rect(&rt, &format!("{row}-end"));
        assert!((r[3] - high).abs() < 0.5, "{row} is {} high", r[3]);
        let gap = (r[0] + r[2]) - (end[0] + end[2]);
        assert!((gap - 16.0).abs() < 0.5, "{row}'s end ends {gap} from its edge");
        assert!(
            (rect(&rt, &format!("{row}-text"))[0] - r[0] - 48.0).abs() < 0.5,
            "{row}'s text starts at 48"
        );
    }
}

#[test]
fn the_switch_turns_photo_previews_off_and_on() {
    let mut rt = runtime("DW-0744");
    assert!(stored(&rt).2);
    press(&mut rt, "row-previews-on");
    assert!(!stored(&rt).2);
    // Off: the card, size and format, and Make again are gone (A-previews-off-1440).
    assert!(find(&rt, "summary-previews-sample").is_none());
    assert!(find(&rt, "row-previews-size").is_none() && find(&rt, "group-previews-again").is_none());
    assert_eq!(
        text(&rt, "row-previews-on-desc"),
        "Off: opening a photo downloads the original"
    );
    assert_eq!(
        text(&rt, "group-previews-uses-note"),
        "This counts toward your storage."
    );
    key(&mut rt, Key::Enter);
    assert!(stored(&rt).2);
}

#[test]
fn a_size_is_chosen_from_its_menu_and_nothing_changes_until_apply() {
    let mut rt = runtime("DW-0744");
    press(&mut rt, "row-previews-size");
    assert_eq!(
        rt.state.settings.pages.previews.menu,
        Some((Field::Size, 3)),
        "opens on 4K"
    );
    assert!(find(&rt, "menu-previews").is_some());
    // The keys: Up moves to 2K, Enter takes it.
    key(&mut rt, Key::Up);
    key(&mut rt, Key::Enter);
    assert!(find(&rt, "menu-previews").is_none());
    assert_eq!(
        rt.state.settings.previews.draft,
        Some((PreviewSize::K2, PreviewFormat::Heic))
    );
    // The page offers Apply under its card, with the cost to come; the dialog is not open yet.
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(
        text(&rt, "group-previews-options-note"),
        "The old ones stay until the new ones have uploaded."
    );
    assert_eq!(text(&rt, "previews-apply-label"), "Apply to 2,431 photos\u{2026}");
    assert_eq!(text(&rt, "row-previews-size-menu-label"), "2K");
    assert_eq!(text(&rt, "summary-previews-sample-title"), "2K HEIC \u{b7} 640 KB");
    assert_eq!(stored(&rt).0, PreviewSize::K4);
    let scene = runtime("A-previews-change");
    assert_eq!(scene.state.settings.previews.draft, rt.state.settings.previews.draft);

    press(&mut rt, "previews-apply");
    assert_eq!(rt.state.settings.dialog, Some(Dialog::ApplyPreviews));
    assert_eq!(text(&rt, "dlg-title"), "Apply 2K HEIC to 2,431 photos?");
    assert_eq!(
        text(&rt, "dlg-sub"),
        "Previews go from about 3.1 GB to about 1.6 GB of your storage. The old ones stay until the new ones have uploaded."
    );
    assert_eq!(text(&rt, "btn-1-label"), "Apply to 2,431 photos");
    assert_eq!(stored(&rt).0, PreviewSize::K4);
    let scene = runtime("A-previews-apply");
    assert_eq!(scene.state.settings.dialog, rt.state.settings.dialog);

    // Cancel in the question goes back to the page with the choice still drafted; Cancel under the card drops it.
    press(&mut rt, "btn-2");
    assert_eq!(rt.state.settings.dialog, None);
    assert!(rt.state.settings.previews.draft.is_some());
    press(&mut rt, "previews-cancel");
    assert_eq!(rt.state.settings.previews.draft, None);
    assert_eq!(stored(&rt).0, PreviewSize::K4);
    assert_eq!(rt.state.settings.toast, None);
}

#[test]
fn apply_stores_the_choice_and_says_previews_are_being_made() {
    let mut rt = runtime("A-previews-apply");
    press(&mut rt, "btn-1");
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!((stored(&rt).0, stored(&rt).1), (PreviewSize::K2, PreviewFormat::Heic));
    assert_eq!(rt.state.settings.toast, Some(REBUILDING));
    assert_eq!(text(&rt, "toast-0-text"), REBUILDING);
    assert_eq!(text(&rt, "summary-previews-sample-title"), "2K HEIC \u{b7} 640 KB");
    assert_eq!(text(&rt, "row-previews-size-menu-label"), "2K");
    assert!(find(&rt, "previews-apply").is_none(), "nothing is drafted any more");
}

#[test]
fn a_format_is_chosen_from_its_menu_and_the_stored_choice_drafts_nothing() {
    let mut rt = runtime("DW-0744");
    // 4K is the stored size: taking it again drafts nothing.
    press(&mut rt, "row-previews-size");
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.settings.previews.draft, None);
    press(&mut rt, "row-previews-format");
    assert_eq!(rt.state.settings.pages.previews.menu, Some((Field::Format, 0)));
    key(&mut rt, Key::Down);
    key(&mut rt, Key::Enter);
    assert_eq!(
        rt.state.settings.previews.draft,
        Some((PreviewSize::K4, PreviewFormat::Jpeg))
    );
    press(&mut rt, "previews-apply");
    assert_eq!(text(&rt, "dlg-title"), "Apply 4K JPEG to 2,431 photos?");
    // Esc is Cancel of the question.
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(stored(&rt).1, PreviewFormat::Heic);
}

#[test]
fn esc_closes_the_menu_and_nothing_is_drafted() {
    let mut rt = runtime("DW-0744");
    press(&mut rt, "row-previews-format");
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.settings.pages.previews.menu, None);
    assert_eq!(rt.state.settings.previews.draft, None);
    assert_eq!(
        rt.state.shell.app.screen(),
        Screen::Settings(SettingsPane::ThumbnailsAndPreviews),
        "the page stays"
    );
}

#[test]
fn compare_opens_and_done_without_a_change_just_goes_back() {
    let mut rt = runtime("DW-0744");
    press(&mut rt, "previews-compare");
    assert_eq!(rt.state.settings.dialog, Some(Dialog::Compare));
    assert_eq!(rt.state.settings.previews.compare.mode, CompareMode::Wipe);
    assert_eq!(text(&rt, "cmp-tag-0"), "Original \u{b7} 30.9 MB");
    assert_eq!(text(&rt, "cmp-tag-1"), "4K HEIC \u{b7} 1.0 MB");
    assert_eq!(text(&rt, "cmp-opt-0-bytes"), "213 KB");
    assert_eq!(text(&rt, "cmp-opt-5-bytes"), "2.1 MB");
    assert_eq!(text(&rt, "btn-2-label"), "Choose photo\u{2026}");
    let scene = runtime("DW-0745");
    assert_eq!(scene.state.settings.dialog, rt.state.settings.dialog);
    press(&mut rt, "btn-1");
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(rt.state.settings.pane, Pane::Previews);
    assert!(find(&rt, "cmp").is_none());
}

#[test]
fn done_with_another_choice_goes_back_with_it_drafted_and_apply_asks() {
    let mut rt = runtime("A-previews-compare");
    press(&mut rt, "cmp-opt-1-tab");
    assert_eq!(
        rt.state.settings.previews.draft,
        Some((PreviewSize::P1080, PreviewFormat::Heic))
    );
    assert_eq!(text(&rt, "cmp-tag-1"), "1080p HEIC \u{b7} 420 KB");
    assert_eq!(stored(&rt).0, PreviewSize::K4);
    press(&mut rt, "btn-1");
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(text(&rt, "previews-apply-label"), "Apply to 2,431 photos\u{2026}");
    press(&mut rt, "previews-apply");
    assert_eq!(rt.state.settings.dialog, Some(Dialog::ApplyPreviews));
    assert_eq!(text(&rt, "dlg-title"), "Apply 1080p HEIC to 2,431 photos?");
    assert_eq!(stored(&rt).0, PreviewSize::K4);
}

#[test]
fn esc_in_the_compare_view_is_done() {
    let mut rt = runtime("A-previews-compare");
    press(&mut rt, "cmp-opt-0-tab");
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(
        rt.state.settings.previews.draft,
        Some((PreviewSize::P720, PreviewFormat::Heic))
    );
    // The same with no control of the view focused (a choice made with the pointer): the
    // open view holds the keyboard itself, so Esc is always its dismiss.
    let mut rt = runtime("A-previews-compare");
    rt.state.settings.pick_in_compare(Some(PreviewSize::K2), None);
    settle(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some("scrim"));
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(
        rt.state.settings.previews.draft,
        Some((PreviewSize::K2, PreviewFormat::Heic))
    );
    // And with nothing chosen it only closes the view; settings stays open.
    let mut rt = runtime("A-previews-compare");
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(rt.state.settings.previews.draft, None);
    assert_eq!(
        rt.state.shell.app.screen(),
        Screen::Settings(SettingsPane::ThumbnailsAndPreviews)
    );
}

#[test]
fn the_compare_view_stacks_wipes_and_flips() {
    let mut rt = runtime("DW-0745");
    tab_to(&mut rt, "cmp-photo");
    key(&mut rt, Key::Right);
    let moved = rt.state.settings.previews.compare.wipe;
    assert!((moved - 0.5).abs() > 0.01, "an arrow key moves the wipe line: {moved}");
    press(&mut rt, "cmp-seg-0-tab");
    assert_eq!(rt.state.settings.previews.compare.mode, CompareMode::Stacked);
    assert!(find(&rt, "cmp-tag-0-pic").is_some() && find(&rt, "cmp-tag-1-pic").is_some());
    press(&mut rt, "cmp-seg-2-tab");
    assert_eq!(rt.state.settings.previews.compare.mode, CompareMode::Flip);
    assert!(find(&rt, "cmp-tag-1").is_some() && find(&rt, "cmp-tag-0").is_none());
    press(&mut rt, "cmp-photo");
    assert!(rt.state.settings.previews.compare.original_showing);
    assert!(find(&rt, "cmp-tag-0").is_some() && find(&rt, "cmp-tag-1").is_none());
}

/// Item I: pressing or dragging on the picture moves the wipe line to the pointer, also past the picture's edge.
#[test]
fn the_wipe_line_follows_the_pointer_over_the_picture() {
    let mut state = init();
    assert!(super::scene("A-previews-compare", &mut state));
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (1440.0, 900.0), env);
    rt.on_key = Some(host::on_key);
    rt.poll = Some(host::poll);
    rt.frame(0.0);
    settle(&mut rt);
    let photo = rect(&rt, "cmp-photo");
    let at = |share: f32| (photo[0] + photo[2] * share, photo[1] + photo[3] * 0.5);
    let wipe = |rt: &Runtime<State>| rt.state.settings.previews.compare.wipe;
    let (x0, y0) = at(0.5);
    rt.pointer_move(x0, y0);
    rt.frame(0.0);
    rt.pointer_down(x0, y0);
    rt.frame(0.0);
    for share in [0.4, 0.3, 0.2] {
        let (x, y) = at(share);
        rt.pointer_move(x, y);
        rt.frame(0.0);
        assert!((wipe(&rt) - share).abs() < 0.01, "line at {share}: {}", wipe(&rt));
    }
    // Out of the picture on the left: the line stops at its edge.
    rt.pointer_move(photo[0] - 60.0, y0);
    rt.frame(0.0);
    assert!(wipe(&rt) < 0.01, "left of the picture: {}", wipe(&rt));
    let (x, y) = at(0.8);
    rt.pointer_move(x, y);
    rt.frame(0.0);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!((wipe(&rt) - 0.8).abs() < 0.01, "{}", wipe(&rt));
}

/// Compare's larger view (win-18b): the view fills the window's content area and its picture, 16:10, takes at least
/// 80 % of that area's width or height, at 1440 x 900 and 960 x 640, light and dark; the wipe line sits at half of it.
#[test]
fn the_compare_view_fills_the_window_and_its_photo_is_large() {
    for (w, h) in [(1440.0, 900.0), (960.0, 640.0)] {
        for dark in [false, true] {
            let mut state = init();
            assert!(super::scene("A-previews-compare", &mut state));
            let env = Env {
                system_dark: dark,
                scale: 2.0,
            };
            let mut rt = Runtime::new(state, view, (w, h), env);
            rt.on_key = Some(host::on_key);
            rt.poll = Some(host::poll);
            rt.frame(0.0);
            settle(&mut rt);
            let body = rect(&rt, "body");
            let sheet = rect(&rt, "cmp");
            assert!(
                (sheet[2] - body[2]).abs() < 1.0 && (sheet[3] - body[3]).abs() < 1.0,
                "{w}: the view fills the content area: {sheet:?} in {body:?}"
            );
            let photo = rect(&rt, "cmp-photo");
            assert!((photo[2] / photo[3] - 1.6).abs() < 0.02, "16:10: {photo:?}");
            assert!(
                photo[2] >= 0.8 * body[2] - 0.5 || photo[3] >= 0.8 * body[3] - 0.5,
                "{w} x {h} dark {dark}: the photo {photo:?} is under 80 % of {body:?}"
            );
            assert!(
                photo[0] >= body[0] && photo[0] + photo[2] <= body[0] + body[2],
                "inside the window"
            );
            let line = rect(&rt, "cmp-wipe");
            assert!(
                ((line[0] + line[2] / 2.0) - (photo[0] + photo[2] / 2.0)).abs() < 1.5,
                "wiped at half"
            );
            assert!(find(&rt, "cmp-seg").is_some() && find(&rt, "btn-1").is_some());
        }
    }
}

#[test]
fn choose_photo_asks_the_shell_for_the_picker() {
    let mut rt = runtime("DW-0745");
    press(&mut rt, "btn-2");
    assert_eq!(rt.state.settings.take_intents(), vec![Intent::Open("choose-photo")]);
    assert_eq!(rt.state.settings.dialog, Some(Dialog::Compare), "the view stays open");
}

#[test]
fn the_back_button_goes_up_to_storage_and_rebuild_says_so() {
    let mut rt = runtime("DW-0744");
    press(&mut rt, "row-previews-rebuild");
    assert_eq!(rt.state.settings.toast, Some(REBUILDING));
    press(&mut rt, "set-back");
    assert_eq!(rt.state.shell.app.screen(), Screen::Settings(SettingsPane::Storage));
    assert_eq!(rt.state.settings.pane, Pane::Storage);
}

#[test]
fn clear_empties_the_saved_copies_and_says_so() {
    let mut rt = runtime("A-previews");
    press(&mut rt, "row-previews-saved");
    assert_eq!(rt.state.settings.drive.storage().previews.used, "0 GB");
    assert_eq!(text(&rt, "toast-0-text"), "Thumbnails and previews cleared");
    assert_eq!(
        text(&rt, "row-previews-saved-desc"),
        "Nothing saved. Photos download again when you open them"
    );
    // Nothing is saved: Clear is dimmed and takes no press.
    assert!(find(&rt, "row-previews-saved-clear").is_some());
    assert_eq!(find(&rt, "row-previews-saved").map(|e| e.role), Some("listitem"));
    let scene = runtime("A-previews-cleared");
    assert_eq!(scene.state.settings.drive.storage().previews.used, "0 GB");
}

/// Change… opens the limit; Cancel changes nothing, Save stores it.
#[test]
fn change_opens_the_limit_cancel_changes_nothing_and_save_stores_it() {
    let mut rt = runtime("A-previews");
    press(&mut rt, "row-previews-limit");
    assert_eq!(rt.state.settings.dialog, Some(Dialog::Limit(Kept::Previews)));
    assert_eq!(text(&rt, "dlg-title"), "Limit for saved copies");
    assert_eq!(text(&rt, "dlg-figure"), "20 GB");
    let scene = runtime("A-previews-limit");
    assert_eq!(scene.state.settings.dialog, rt.state.settings.dialog);
    rt.state.settings.draft_gb = 40;
    settle(&mut rt);
    press(&mut rt, "btn-2");
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(
        rt.state.settings.drive.storage().previews.limit.gb,
        20,
        "Cancel changes nothing"
    );
    assert_eq!(text(&rt, "row-previews-limit-desc"), "20 GB. All 2,431 photos fit");

    press(&mut rt, "row-previews-limit");
    rt.state.settings.draft_gb = 40;
    settle(&mut rt);
    press(&mut rt, "btn-1");
    assert_eq!(rt.state.settings.dialog, None);
    assert_eq!(rt.state.settings.drive.storage().previews.limit.gb, 40);
}

#[test]
fn making_thumbnails_says_where_it_is_and_offers_stop() {
    let rt = runtime("A-previews-making");
    assert_eq!(text(&rt, "row-previews-missing-desc"), "Making thumbnails: 12 of 48");
    assert_eq!(text(&rt, "row-previews-missing-button-label"), "Stop");
    let rt = runtime("A-previews");
    assert_eq!(
        text(&rt, "row-previews-missing-desc"),
        "For photos uploaded without one, for example from the web"
    );
    assert_eq!(text(&rt, "row-previews-missing-button-label"), "Make");
}

#[test]
fn the_error_scene_says_why_and_keeps_the_copies_on_this_pc() {
    let rt = runtime("A-previews-error");
    assert_eq!(
        text(&rt, "previews-failed-title"),
        "Couldn't load your preview settings"
    );
    assert_eq!(text(&rt, "previews-failed-line"), "Beebeeb didn't answer.");
    assert!(find(&rt, "row-previews-saved").is_some());
    assert_eq!(text(&rt, "row-previews-limit-desc"), "20 GB");
}

/// A source that knows nothing of this pane: only the trait's default bodies answer.
pub(super) struct Bare(pub(super) BoardDrive);

impl DriveSettings for Bare {
    fn storage(&self) -> Storage {
        self.0.storage()
    }
    fn set_limit(&mut self, which: Kept, gb: u32) {
        self.0.set_limit(which, gb);
    }
    fn clear(&mut self, which: Kept) {
        self.0.clear(which);
    }
    fn sync(&self) -> SyncPane {
        self.0.sync()
    }
    fn set_status_on_files(&mut self, on: bool) {
        self.0.set_status_on_files(on);
    }
    fn set_open_at_login(&mut self, on: bool) {
        self.0.set_open_at_login(on);
    }
    fn set_paused(&mut self, paused: bool) {
        self.0.set_paused(paused);
    }
    fn sync_anyway(&mut self) {
        self.0.sync_anyway();
    }
    fn repair(&mut self) {
        self.0.repair();
    }
    fn turn_off_explorer(&mut self) {
        self.0.turn_off_explorer();
    }
    fn insights(&self) -> &Insights {
        self.0.insights()
    }
    fn reload_insights(&mut self) {
        self.0.reload_insights();
    }
}

/// A source that answers this pane with one fixed state and counts the reloads asked.
struct Probe(Bare, PhotoPreviews, std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl DriveSettings for Probe {
    fn storage(&self) -> Storage {
        self.0 .0.storage()
    }
    fn set_limit(&mut self, which: Kept, gb: u32) {
        self.0 .0.set_limit(which, gb);
    }
    fn clear(&mut self, which: Kept) {
        self.0 .0.clear(which);
    }
    fn sync(&self) -> SyncPane {
        self.0 .0.sync()
    }
    fn set_status_on_files(&mut self, on: bool) {
        self.0 .0.set_status_on_files(on);
    }
    fn set_open_at_login(&mut self, on: bool) {
        self.0 .0.set_open_at_login(on);
    }
    fn set_paused(&mut self, paused: bool) {
        self.0 .0.set_paused(paused);
    }
    fn sync_anyway(&mut self) {
        self.0 .0.sync_anyway();
    }
    fn repair(&mut self) {
        self.0 .0.repair();
    }
    fn turn_off_explorer(&mut self) {
        self.0 .0.turn_off_explorer();
    }
    fn insights(&self) -> &Insights {
        self.0 .0.insights()
    }
    fn reload_insights(&mut self) {
        self.0 .0.reload_insights();
    }
    fn photo_previews(&self) -> PhotoPreviews {
        self.1.clone()
    }
    fn reload_previews(&mut self) {
        self.2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn probed(answer: PhotoPreviews) -> (Runtime<State>, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let mut state = init();
    assert!(super::scene("DW-0744", &mut state));
    let reloads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    state.settings.drive = Box::new(Probe(Bare(BoardDrive::new()), answer, reloads.clone()));
    (start(state), reloads)
}

#[test]
fn loading_empty_and_failed_say_what_they_are() {
    let (rt, _) = probed(PhotoPreviews::Loading);
    assert!(find(&rt, "skeleton").is_some() && find(&rt, "skeleton-sample").is_some());
    assert!(!says(&rt, "2,431") && find(&rt, "row-previews-on").is_none());

    let (rt, _) = probed(PhotoPreviews::NotBound("Unlock Beebeeb with this account."));
    assert!(find(&rt, "previews-locked").is_some() && says(&rt, "Unlock Beebeeb with this account."));
    assert!(find(&rt, "skeleton").is_none(), "a locked vault never reads as loading");

    let (mut rt, reloads) = probed(PhotoPreviews::Failed("Couldn't reach Beebeeb."));
    assert!(find(&rt, "previews-failed").is_some() && says(&rt, "Couldn't reach Beebeeb."));
    assert!(find(&rt, "row-previews-on").is_none());
    // The copies on this PC are the Storage source's own: they stay, with their limit.
    assert!(find(&rt, "row-previews-saved").is_some() && find(&rt, "row-previews-limit").is_some());
    press(&mut rt, "previews-failed-retry");
    assert_eq!(
        reloads.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "Try again reads again"
    );
}

#[test]
fn a_source_that_does_not_answer_draws_no_sample_value() {
    let mut state = init();
    assert!(super::scene("DW-0744", &mut state));
    state.settings.drive = Box::new(Bare(BoardDrive::new()));
    let mut rt = start(state);
    // The shell's "not built yet" frame: no pane, no value, and no error that is not one.
    assert!(find(&rt, "set-main").is_none());
    for sample in ["2,431", "30.9 MB", "3.1 GB", "4K HEIC", "Couldn't load"] {
        assert!(!says(&rt, sample), "not drawn: {sample}");
    }
    assert!(find(&rt, "previews-compare").is_none() && find(&rt, "row-previews-on").is_none());
    // And its controls' entry points do nothing.
    rt.state.settings.open_compare();
    rt.state.settings.choose_previews(Some(PreviewSize::K2), None);
    settle(&mut rt);
    assert_eq!(rt.state.settings.dialog, None);
}

#[test]
fn a_build_that_ships_draws_no_sample_value_on_thumbnails_and_previews() {
    let mut state = init();
    assert!(super::scene("DW-0744", &mut state));
    state.settings.drive = super::drive::first(false);
    let rt = start(state);
    assert!(find(&rt, "set-main").is_none(), "the shell's not-built-yet frame");
    for sample in ["2,431", "30.9 MB", "3.1 GB"] {
        assert!(!says(&rt, sample), "no sample value: {sample}");
    }
}

/// Every size and format can be stored by presses; three of the eight pairs have no measured
/// weight on the fixture. The sample line never leaves a separator dangling: it says the
/// weight, or that there is none yet.
#[test]
fn every_size_and_format_says_its_weight_or_that_it_is_not_measured() {
    let mut unmeasured = 0;
    for size in PreviewSize::ALL {
        for format in PreviewFormat::ALL {
            let mut rt = runtime("DW-0744");
            rt.state.settings.choose_previews(Some(size), Some(format));
            rt.state.settings.apply_previews();
            settle(&mut rt);
            let line = format!(
                "{} / {}",
                text(&rt, "summary-previews-sample-title"),
                text(&rt, "summary-previews-sample-line")
            );
            let name = super::previews::name(size, format);
            assert!(!line.contains("\u{b7} /") && !line.contains("  "), "{name}: {line}");
            let weight = match rt.state.settings.drive.photo_previews() {
                PhotoPreviews::Ready(p) => p.weight(size, format),
                _ => panic!("the fixture answers"),
            };
            let says = weight.clone().unwrap_or_else(|| NOT_MEASURED.to_string());
            assert_eq!(line, format!("{name} \u{b7} {says} / The original is 30.9 MB"));
            unmeasured += usize::from(weight.is_none());
            // The compare view's tag and the question never dangle either.
            rt.state.settings.open_compare();
            settle(&mut rt);
            let tag = text(&rt, "cmp-tag-1");
            assert!(tag == name || tag.starts_with(&format!("{name} \u{b7} ")), "{tag}");
            assert!(!tag.ends_with('\u{b7}') && !tag.ends_with(' '), "{tag}");
        }
    }
    assert_eq!(unmeasured, 3, "the fixture's unmeasured pairs");
}
