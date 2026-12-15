//! Tests of the first run: the owner's findings on the first-run window (one caption, nothing cut
//! off at 100 %, 125 % and 150 %, the compare view inside the window, a bundled sample photo), every
//! frame's state, the keyboard, names and roles.

use rune::{Env, Key, KeyEvent, Mods, Runtime};

use super::source::{
    Explorer, FixtureSetupSource, PreviewFormat, PreviewSize, Script, SetupSource, BUNDLED_SAMPLE_PNG,
};
use super::{scene, Answered, CompareMode, Intent, Setting, Step, Ui, SHEET};
use crate::shell::app::Event;
use crate::{init, view, State};

#[path = "folder_tests.rs"]
mod folder_tests;

/// The first-run window's client area on the board (960 x 640 less the 1 px frame the OS draws).
const WINDOW: (f32, f32) = (958.0, 638.0);

const FRAMES: [(&str, &str); 11] = [
    ("DW-0201", "Add a passkey"),
    ("DW-0202", "Lock Beebeeb"),
    ("DW-0203", "Back up your folders"),
    ("DW-0204", "Thumbnails and previews"),
    ("DW-0209", "Thumbnails and previews"),
    ("DW-0206", concat!("Beebeeb is in ", beebeeb_engine::file_manager!())),
    (
        "DW-0206b",
        concat!("Adding Beebeeb to ", beebeeb_engine::file_manager!()),
    ),
    (
        "DW-0280",
        concat!("Couldn't add Beebeeb to ", beebeeb_engine::file_manager!()),
    ),
    ("DW-0207", "Stay informed"),
    ("DW-0281", "Open Beebeeb when you log in"),
    ("DW-0208", "You're set up"),
];

fn runtime_at(ui: Ui, scale: f32, dark: bool) -> Runtime<State> {
    let mut state = init();
    crate::shell::host::dispatch(&mut state, Event::Gate(crate::shell::app::GateState::FirstRun));
    state.setup = Some(ui);
    let env = Env {
        system_dark: dark,
        scale,
    };
    let mut rt = Runtime::new(state, view, WINDOW, env);
    rt.on_key = Some(crate::shell::host::on_key);
    rt.frame(0.0);
    rt
}

fn runtime(frame: &str) -> Runtime<State> {
    runtime_at(scene(frame).unwrap_or_else(|| panic!("no scene {frame}")), 2.0, false)
}

fn ui(rt: &mut Runtime<State>) -> &mut Ui {
    rt.state.setup.as_mut().expect("setup is open")
}

fn info(rt: &Runtime<State>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("no element keyed {key}"))
}

fn count(rt: &Runtime<State>, key: &str) -> usize {
    rt.elements()
        .iter()
        .filter(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .count()
}

fn press(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(0.0);
}

fn click(rt: &mut Runtime<State>, key: &str) {
    rt.settle_all();
    rt.frame(0.0);
    let r = info(rt, key).rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

fn focused(rt: &Runtime<State>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn tab_to(rt: &mut Runtime<State>, key: &str) {
    for _ in 0..30 {
        if focused(rt).as_deref() == Some(key) {
            return;
        }
        press(rt, Key::Tab);
    }
    panic!("Tab never reached {key}; focus is on {:?}", focused(rt));
}

fn fixture(script: Script) -> (Ui, super::source::CallLog) {
    let source = FixtureSetupSource::new(script);
    let log = source.log();
    (Ui::new(Box::new(source)), log)
}

// ---------------------------------------------------------------------------
// The owner's findings (task 2445, 2026-11-11 12:46 and 12:50)
// ---------------------------------------------------------------------------

/// "The window has TWO title bars ... with a menu bar": every frame draws exactly one caption
/// bar, one window, and nothing with the role of a menu bar or a menu.
#[test]
fn every_step_has_one_caption_bar_and_no_menu_bar() {
    for (frame, _) in FRAMES {
        let rt = runtime(frame);
        assert_eq!(count(&rt, "caption-bar"), 1, "{frame}: one caption bar");
        assert_eq!(count(&rt, "cap-title"), 1, "{frame}: one window title");
        assert_eq!(count(&rt, "window"), 1, "{frame}: one window");
        let menus = rt
            .elements()
            .iter()
            .filter(|e| !e.exiting && matches!(e.role, "menubar" | "menu" | "menuitem"))
            .count();
        assert_eq!(menus, 0, "{frame}: no menu bar");
        // The caption is the first thing in the window and as wide as it.
        let caption = info(&rt, "caption-bar").rect;
        assert_eq!((caption[0], caption[1], caption[2]), (0.0, 0.0, WINDOW.0), "{frame}");
    }
}

/// "Every step fits the board's 960 x 640 window without scrolling", at 100 %, 125 % and 150 %:
/// every keyed element of every frame lies inside the window, in both themes.
#[test]
fn every_step_fits_the_window_at_100_125_and_150_percent() {
    let mut checked = 0;
    for (frame, _) in FRAMES {
        for scale in [1.0, 1.25, 1.5] {
            let rt = runtime_at(scene(frame).expect("a scene"), scale, false);
            for e in rt.elements() {
                let Some(key) = e.key.as_deref() else { continue };
                if e.exiting {
                    continue;
                }
                let [x, y, w, h] = e.rect;
                assert!(
                    x >= -0.01 && y >= -0.01 && x + w <= WINDOW.0 + 0.01 && y + h <= WINDOW.1 + 0.01,
                    "{frame} at {scale}: {key} is cut off ({x}, {y}, {w} x {h}) in {} x {}",
                    WINDOW.0,
                    WINDOW.1
                );
                checked += 1;
            }
            // The buttons at the foot of the column are whole and inside the main part.
            let main = info(&rt, "au-main").rect;
            let column = info(&rt, "au-col").rect;
            assert!(
                column[1] >= main[1] && column[1] + column[3] <= main[1] + main[3],
                "{frame} at {scale}: the column ({} high) does not fit the main part ({} high)",
                column[3],
                main[3]
            );
        }
    }
    assert!(checked > 11 * 3 * 40, "the check looked at elements ({checked})");
}

/// "The comparison step is a bit too big for the screen": the compare view is the board's
/// 700 x 520 sheet, whole inside the window under the caption, and so is everything in it.
#[test]
fn the_compare_view_fits_inside_the_window() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let rt = runtime_at(scene("DW-0209").expect("a scene"), scale, false);
        let caption = info(&rt, "caption-bar").rect;
        let sheet = info(&rt, "sheet").rect;
        assert_eq!((sheet[2], sheet[3]), SHEET, "at {scale}");
        assert!(
            sheet[1] >= caption[1] + caption[3] - 0.01,
            "at {scale}: under the caption"
        );
        assert!(
            sheet[0] >= 0.0 && sheet[0] + sheet[2] <= WINDOW.0,
            "at {scale}: inside, sideways"
        );
        assert!(sheet[1] + sheet[3] <= WINDOW.1, "at {scale}: its foot is in the window");
        for key in [
            "cmp-done",
            "cmp-seg",
            "cmp-photo",
            "cmp-wipe",
            "cmp-opt-0",
            "cmp-opt-5",
            "cmp-choose",
        ] {
            let r = info(&rt, key).rect;
            assert!(
                r[0] >= sheet[0]
                    && r[1] >= sheet[1]
                    && r[0] + r[2] <= sheet[0] + sheet[2]
                    && r[1] + r[3] <= sheet[1] + sheet[3],
                "at {scale}: {key} is outside the sheet"
            );
        }
    }
}

/// "When somebody just started out the comparison tool should load a photo": the sample ships
/// inside the app, decodes, and is what the step and the compare view draw.
#[test]
fn with_no_photo_of_their_own_the_bundled_sample_is_loaded() {
    let (ui, _) = fixture(Script::default());
    assert!(ui.sample().bundled);
    assert_eq!(&ui.sample().original_png[..], BUNDLED_SAMPLE_PNG);
    assert_eq!(
        &BUNDLED_SAMPLE_PNG[..8],
        b"\x89PNG\r\n\x1a\n",
        "the bundled sample is a PNG"
    );
    let (original, preview) = ui.pictures();
    assert_eq!(original.size(), (1120, 660), "the sample decoded");
    assert_eq!(preview.size(), (1120, 660));
    // A file that is not a picture draws nothing and breaks nothing.
    assert_eq!(super::decode(b"not a png").size(), (0, 0));
    let rt = runtime("DW-0209");
    assert_eq!(info(&rt, "cmp-photo").rect[2..], [560.0, 330.0]);
    assert_eq!(
        info(&runtime("DW-0204"), "prev-thumb").label.as_deref(),
        Some("Sample photo")
    );
}

// ---------------------------------------------------------------------------
// The steps
// ---------------------------------------------------------------------------

#[test]
fn every_frame_draws_its_heading_and_its_place_in_the_steps_in_both_themes() {
    for (i, (frame, title)) in FRAMES.iter().enumerate() {
        for dark in [false, true] {
            let rt = runtime_at(scene(frame).expect("a scene"), 2.0, dark);
            let heading = info(&rt, "title");
            assert_eq!(heading.text.as_deref(), Some(*title), "{frame} (dark: {dark})");
            assert_eq!(heading.role, "heading", "{frame}");
            assert_eq!(
                count(&rt, "skip"),
                usize::from(*frame != "DW-0208"),
                "{frame}: Skip setup"
            );
        }
        let _ = i;
    }
    // Step 4 of 7: three done, one current, three ahead.
    let rt = runtime("DW-0204");
    assert_eq!(
        (0..7).filter(|i| count(&rt, &format!("step-{i}-check")) == 1).count(),
        3
    );
    assert_eq!(
        info(&rt, "step-3-row").label.as_deref(),
        Some("Step 4 of 7: Thumbnails and previews, current step")
    );
}

#[test]
fn the_amber_buttons_walk_the_seven_steps_and_call_the_engine() {
    let (ui_, log) = fixture(Script {
        explorer: Explorer::Added,
        ..Script::default()
    });
    let mut rt = runtime_at(ui_, 2.0, false);
    // Enter presses the step's amber button, seven times.
    for step in [
        Step::Lock,
        Step::Backup,
        Step::Previews,
        Step::Explorer,
        Step::Notifications,
        Step::Login,
        Step::Done,
    ] {
        press(&mut rt, Key::Enter);
        assert_eq!(ui_step(&mut rt), step);
    }
    assert_eq!(
        *log.borrow(),
        [
            "add_passkey",
            "set_app_lock true 5 min",
            "start_backup Desktop, Documents, Pictures",
            "set_previews 4K HEIC",
            "set_notifications true",
            "set_open_at_login true",
        ]
    );
    // "You're set up" says what was chosen, as the board's DW-0208 does.
    let values: Vec<String> = (0..7)
        .map(|i| info(&rt, &format!("item-{i}-value")).text.unwrap_or_default())
        .collect();
    assert_eq!(
        values,
        [
            "Added",
            "On",
            "Desktop, Documents, Pictures",
            "4K HEIC",
            "On",
            "On",
            "On"
        ]
    );
    click(&mut rt, "item-1");
    click(&mut rt, "btn-0");
    assert_eq!(
        ui(&mut rt).take_intents(),
        [Intent::OpenSetting(Setting::AppLock), Intent::OpenDrive]
    );
    assert_eq!(log.borrow().last().map(String::as_str), Some("finish"));
}

fn ui_step(rt: &mut Runtime<State>) -> Step {
    ui(rt).step
}

#[test]
fn not_now_and_skip_turn_nothing_on() {
    let (ui_, log) = fixture(Script::default());
    let mut rt = runtime_at(ui_, 2.0, false);
    click(&mut rt, "btn-1"); // Not now: no passkey
    assert_eq!(ui_step(&mut rt), Step::Lock);
    click(&mut rt, "skip");
    assert_eq!(ui_step(&mut rt), Step::Done);
    // "Not now" on the Lock step is "Continue" with the switch off (Windows Hello is asked first); "Skip setup" from
    // it the same. Nothing else is asked.
    assert_eq!(*log.borrow(), ["set_app_lock false 5 min"]);
    let values: Vec<String> = (0..3)
        .map(|i| info(&rt, &format!("item-{i}-value")).text.unwrap_or_default())
        .collect();
    assert_eq!(values, ["Not added", "Off", "Off"]);
}

#[test]
fn not_now_on_the_lock_step_asks_the_switch_off_like_continue() {
    let (ui_, log) = fixture(Script::default());
    let mut rt = runtime_at(ui_, 2.0, false);
    click(&mut rt, "btn-1"); // passkey: Not now
    assert_eq!(ui_step(&mut rt), Step::Lock);
    click(&mut rt, "btn-1"); // lock: Not now
    assert_eq!(ui_step(&mut rt), Step::Backup);
    assert_eq!(*log.borrow(), ["set_app_lock false 5 min"]);
}

/// Fix-all 2, item 7a (the owner, 2026-12-15): where app lock is off while the person never chose (a Mac without
/// Touch ID) step 2 draws its switch off and no delay row; "Continue" asks for what the switch shows; the switch
/// still turns it on.
#[test]
fn where_app_lock_is_off_by_default_the_lock_step_starts_off_and_still_offers_it() {
    let (ui_, log) = fixture(Script {
        app_lock_off_at_first: true,
        ..Script::default()
    });
    assert!(!ui_.lock_on, "the switch starts where the default is");
    let mut rt = runtime_at(ui_, 2.0, false);
    click(&mut rt, "btn-1"); // passkey: Not now
    assert_eq!(ui_step(&mut rt), Step::Lock);
    assert_eq!(count(&rt, "seg-0-3-tab"), 0, "off never locks: no delay row");
    // The person turns it on: the delay row comes, and "Continue" asks for on.
    click(&mut rt, "item-0-switch");
    assert_eq!(count(&rt, "seg-0-3-tab"), 1);
    click(&mut rt, "btn-0"); // Continue
    assert_eq!(ui_step(&mut rt), Step::Backup);
    assert_eq!(*log.borrow(), ["set_app_lock true 5 min"]);

    // Left as it is: "Continue" asks for off, which is where it is.
    let (ui_, log) = fixture(Script {
        app_lock_off_at_first: true,
        ..Script::default()
    });
    let mut rt = runtime_at(ui_, 2.0, false);
    click(&mut rt, "btn-1"); // passkey: Not now
    click(&mut rt, "btn-0"); // Continue
    assert_eq!(ui_step(&mut rt), Step::Backup);
    assert_eq!(*log.borrow(), ["set_app_lock false 5 min"]);
    // The board's computer (Touch ID is there): on, as before.
    let (ui_, _log) = fixture(Script::default());
    assert!(ui_.lock_on);
}

#[test]
fn a_cancelled_passkey_dialog_stays_on_step_one() {
    let (ui_, _) = fixture(Script {
        passkey_added: false,
        ..Script::default()
    });
    let mut rt = runtime_at(ui_, 2.0, false);
    click(&mut rt, "btn-0");
    assert_eq!(ui_step(&mut rt), Step::Passkey);
    assert!(!ui(&mut rt).results.passkey);
}

#[test]
fn switches_and_choices_work_from_the_keyboard() {
    let mut rt = runtime("DW-0202");
    tab_to(&mut rt, "item-0-switch");
    assert_eq!(info(&rt, "item-0-switch").role, "switch");
    press(&mut rt, Key::Text(" ".into()));
    assert!(!ui(&mut rt).lock_on, "Space turns the switch off");
    // Off never locks: no "Lock again after" while the switch is off.
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(count(&rt, "seg-0-3-tab"), 0, "no delay row with app lock off");
    press(&mut rt, Key::Text(" ".into()));
    assert!(ui(&mut rt).lock_on, "Space turns it on again");
    click(&mut rt, "seg-0-3-tab");
    assert_eq!(ui(&mut rt).lock_after, super::source::LockAfter::Min60);
    assert_eq!(info(&rt, "seg-0-on").label.as_deref(), Some("60 min"));

    // With every folder off there is nothing to back up: the amber button takes no press.
    let mut rt = runtime("DW-0203");
    for i in 0..3 {
        click(&mut rt, &format!("item-{i}-switch"));
    }
    click(&mut rt, "btn-0");
    assert_eq!(ui_step(&mut rt), Step::Backup);
    click(&mut rt, "item-3-switch");
    click(&mut rt, "btn-0");
    assert_eq!(ui(&mut rt).results.backup, ["Music"]);
}

#[test]
fn file_explorer_failing_offers_try_again_and_a_way_on() {
    let mut rt = runtime("DW-0280");
    assert_eq!(info(&rt, "explorer-failed").role, "group");
    assert_eq!(
        info(&rt, "side-status").text.as_deref(),
        Some(beebeeb_engine::os_words::for_this_os("Couldn't add Beebeeb to File Explorer").as_str())
    );
    // Try again: the fixture's second registration works, and setup goes on at this step (DW-0206).
    click(&mut rt, "explorer-failed-retry");
    assert_eq!(ui_step(&mut rt), Step::Explorer);
    assert_eq!(
        info(&rt, "title").text.as_deref(),
        Some(concat!("Beebeeb is in ", beebeeb_engine::file_manager!()))
    );
    let mut rt = runtime("DW-0280");
    click(&mut rt, "btn-0");
    assert_eq!(ui_step(&mut rt), Step::Notifications);
}

// ---------------------------------------------------------------------------
// The compare view
// ---------------------------------------------------------------------------

#[test]
fn compare_opens_from_step_four_and_done_or_esc_returns_with_the_choice() {
    let mut rt = runtime("DW-0204");
    click(&mut rt, "btn-0");
    assert_eq!(count(&rt, "sheet"), 1);
    assert_eq!(info(&rt, "sheet").role, "dialog");
    assert_eq!(focused(&rt).as_deref(), Some("cmp-done"), "focus moves into the view");
    // Behind the view nothing takes a press: Skip setup and the amber button do nothing.
    ui(&mut rt).skip();
    ui(&mut rt).go_on();
    assert_eq!(ui_step(&mut rt), Step::Previews);
    // A size and a format are chosen in the view.
    click(&mut rt, "cmp-opt-1-tab");
    click(&mut rt, "cmp-opt-5-tab");
    press(&mut rt, Key::Escape);
    assert_eq!(count(&rt, "sheet"), 0);
    let (size, format) = (ui(&mut rt).size, ui(&mut rt).format);
    assert_eq!((size, format), (PreviewSize::P1080, PreviewFormat::Jpeg));
    assert_eq!(focused(&rt).as_deref(), Some("btn-0"), "focus returns to Compare");
    // The board states no weight for 1080p JPEG, so none is shown (never an invented one).
    assert_eq!(count(&rt, "prev-size-bytes"), 0);
    click(&mut rt, "btn-0");
    click(&mut rt, "cmp-done");
    assert_eq!(count(&rt, "sheet"), 0);
}

#[test]
fn the_wipe_line_follows_the_arrow_keys_and_the_modes_switch() {
    let mut rt = runtime("DW-0209");
    let at = |rt: &mut Runtime<State>| {
        rt.settle_all();
        rt.frame(0.0);
        info(rt, "cmp-wipe").rect[0]
    };
    let middle = at(&mut rt);
    // The photo is a slider: with focus on it the arrow keys move the line.
    tab_to(&mut rt, "cmp-photo");
    assert_eq!(info(&rt, "cmp-photo").role, "slider");
    press(&mut rt, Key::Right);
    assert_eq!(
        ui(&mut rt).compare.map(|c| c.wipe),
        Some(0.55),
        "Right moves the line a step"
    );
    assert!(at(&mut rt) > middle, "Right moves the line right");
    for _ in 0..30 {
        press(&mut rt, Key::Left);
    }
    let photo = info(&rt, "cmp-photo").rect;
    assert!(at(&mut rt) >= photo[0] - 1.0, "the line stays on the photo");
    assert_eq!(ui(&mut rt).compare.map(|c| c.wipe), Some(0.0));
    click(&mut rt, "cmp-seg-0-tab");
    assert_eq!(ui(&mut rt).compare.map(|c| c.mode), Some(CompareMode::Stacked));
    assert_eq!(count(&rt, "cmp-wipe"), 0);
    assert_eq!(
        count(&rt, "cmp-tag-0") + count(&rt, "cmp-tag-1"),
        2,
        "both pictures, named"
    );
    click(&mut rt, "cmp-seg-2-tab");
    assert_eq!(count(&rt, "cmp-tag-1"), 1, "flip starts on the preview");
    click(&mut rt, "cmp-photo");
    assert_eq!(count(&rt, "cmp-tag-0"), 1, "a press shows the original");
}

#[test]
fn choose_photo_asks_the_engine_for_another_photo() {
    let (mut ui_, log) = fixture(Script::default());
    while ui_.step < Step::Previews {
        if ui_.step == Step::Passkey {
            ui_.add_passkey()
        } else {
            ui_.go_on()
        }
    }
    ui_.open_compare();
    let mut rt = runtime_at(ui_, 2.0, false);
    click(&mut rt, "cmp-choose");
    assert_eq!(log.borrow().last().map(String::as_str), Some("choose_photo"));
}

#[test]
fn the_fixture_holds_only_what_the_board_states() {
    let source = FixtureSetupSource::new(Script::default());
    assert_eq!(source.folders().len(), 6);
    assert_eq!(source.folders().iter().filter(|f| f.on).count(), 3);
    let known = PreviewSize::ALL
        .iter()
        .flat_map(|s| PreviewFormat::ALL.iter().map(move |f| (*s, *f)))
        .filter(|(s, f)| source.weight(*s, *f).is_some())
        .count();
    assert_eq!(known, 5, "four sizes as HEIC and JPEG at 4K: the board's five weights");
}

/// With no setup state the registered frame shows the shell's "not built yet" frame, never the
/// fixture's sample values.
#[test]
fn without_a_setup_state_no_sample_value_is_shown() {
    let mut state = init();
    crate::shell::host::dispatch(&mut state, Event::Gate(crate::shell::app::GateState::FirstRun));
    assert!(state.setup.is_none());
    let mut rt = Runtime::new(
        state,
        view,
        WINDOW,
        Env {
            system_dark: false,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert_eq!(count(&rt, "au-col"), 0);
    assert!(rt.elements().iter().all(|e| e.text.as_deref() != Some("Add a passkey")));
}

/// A source that answers a switch after the press: the value drawn is the one the answer names, never the one
/// that was asked for; a change that did not happen is kept as that until the next answer.
#[test]
fn an_answered_switch_draws_what_the_answer_says_not_what_was_asked() {
    use super::source::{Outcome, Switch};
    let mut ui = Ui::new(Box::new(FixtureSetupSource::new(Script::default())));
    ui.results.open_at_login = true;
    ui.results.notifications = true;
    // Asked on, and the entry is off: the change did not happen, and the row says what is set.
    ui.take_in(Outcome {
        switch: Switch::OpenAtLogin,
        done: false,
        now: Some(false),
    });
    assert!(!ui.results.open_at_login, "what the answer names");
    assert_eq!(ui.answered(Switch::OpenAtLogin), Some(Answered::NotChanged));
    // Not done, and what is set is not known: the asked value is not claimed either way.
    ui.take_in(Outcome {
        switch: Switch::Notifications,
        done: false,
        now: None,
    });
    assert_eq!(ui.answered(Switch::Notifications), Some(Answered::Unknown));
    // The next answer for the same switch replaces the last: made, so nothing is left to say.
    ui.take_in(Outcome {
        switch: Switch::OpenAtLogin,
        done: true,
        now: Some(true),
    });
    assert!(ui.results.open_at_login);
    assert_eq!(ui.answered(Switch::OpenAtLogin), None);
    assert_eq!(
        ui.answered(Switch::Notifications),
        Some(Answered::Unknown),
        "the other one stands"
    );
    // Made, and what is set could not be read back: it was made (the value that was asked for stands).
    ui.results.notifications = true;
    ui.take_in(Outcome {
        switch: Switch::Notifications,
        done: true,
        now: None,
    });
    assert!(ui.results.notifications);
    assert_eq!(ui.answered(Switch::Notifications), None);
    // The fixture's changes are made at once: nothing waits, every step is answered for, and no folder is
    // asked for (the board).
    assert!(Step::STEPS.into_iter().all(|step| ui.available(step)));
    assert!(ui.opens_settings() && !ui.asks_folder() && !ui.can_choose_again());
}

// ---------------------------------------------------------------------------
// Step 1, "Add a passkey", with the password (the engine's own path: `engine_host/setup_passkey_tests.rs`)
// ---------------------------------------------------------------------------

/// What the person types into step 1's field: invented.
const TYPED: &str = "an invented one";

/// Each refusal says its own line (Settings › Passkeys' words) as an alert; step 1 stays, and "Not now" or "Skip
/// setup" still leave it, with "Not added" on "You're set up".
#[test]
fn setup_add_passkey_each_refusal_says_its_line_and_step_one_stays_skippable() {
    use super::source::PasskeyRefused;
    let every = [
        (
            PasskeyRefused::WrongPassword,
            "Incorrect password. Nothing was changed.",
        ),
        (
            PasskeyRefused::Cancelled,
            "Adding the passkey was cancelled. Nothing was changed.",
        ),
        (
            PasskeyRefused::Offline,
            "Beebeeb can't be reached. Nothing was changed.",
        ),
        (
            PasskeyRefused::TooManyTries,
            "Too many tries. Wait a moment, then try again. Nothing was changed.",
        ),
        (
            PasskeyRefused::NotOnThisPc,
            &*Box::leak(
                beebeeb_engine::os_words::for_this_os("Passkeys are not available on this PC. Nothing was changed.")
                    .into_boxed_str(),
            ),
        ),
        (
            PasskeyRefused::NotAdded,
            "The passkey was not added. Nothing was changed.",
        ),
    ];
    for (why, words) in every {
        assert_eq!(super::passkey::refused_words(why), Some(words), "{why:?}");
        for leave in ["btn-1", "skip"] {
            let (mut ui_, log) = fixture(Script {
                passkey_added: false,
                passkey_refused: why,
                ..Script::default()
            });
            ui_.passkey_password.replace_text(TYPED);
            let mut rt = runtime_at(ui_, 2.0, false);
            click(&mut rt, "btn-0");
            assert_eq!(ui_step(&mut rt), Step::Passkey, "{why:?}: step 1 stays");
            assert_eq!(info(&rt, "passkey-refused").role, "alert", "{why:?}");
            assert_eq!(
                rt.elements().iter().filter(|e| !e.exiting && e.role == "alert").count(),
                1,
                "{why:?}: said once (the field is not in error as well)"
            );
            assert!(
                rt.elements()
                    .iter()
                    .any(|e| !e.exiting && e.text.as_deref() == Some(words)),
                "{why:?}: {words}"
            );
            assert!(!ui(&mut rt).results.passkey, "{why:?}");
            assert_eq!(*log.borrow(), ["add_passkey"], "{why:?}");
            click(&mut rt, leave);
            assert_eq!(
                ui_step(&mut rt),
                if leave == "skip" { Step::Done } else { Step::Lock },
                "{why:?}: {leave}"
            );
            assert_eq!(count(&rt, "passkey-refused"), 0, "{why:?}: the line goes with the step");
            if leave == "skip" {
                assert_eq!(info(&rt, "item-0-value").text.as_deref(), Some("Not added"), "{why:?}");
            }
        }
    }
}

/// A press with no password: the field asks for it (Settings › Passkeys' words), focus goes there, and no line of a
/// refusal is drawn.
#[test]
fn setup_add_passkey_an_empty_password_is_asked_for_in_the_field() {
    use super::source::PasskeyRefused;
    let (ui_, _) = fixture(Script {
        passkey_added: false,
        passkey_refused: PasskeyRefused::NoPassword,
        ..Script::default()
    });
    let mut rt = runtime_at(ui_, 2.0, false);
    assert!(rt
        .elements()
        .iter()
        .any(|e| !e.exiting && e.text.as_deref() == Some("To confirm it's you.")));
    click(&mut rt, "btn-0");
    assert_eq!(ui_step(&mut rt), Step::Passkey);
    assert!(rt
        .elements()
        .iter()
        .any(|e| !e.exiting && e.text.as_deref() == Some("Enter your password to confirm it's you.")));
    assert_eq!(count(&rt, "passkey-refused"), 0);
    assert_eq!(focused(&rt).as_deref(), Some(super::PASSWORD_KEY));
}

/// The password is never drawn as text, is wiped from the field right after it was handed over (added or not), and
/// when step 1 is left with "Not now" or "Skip setup"; the field stays a secure one.
#[test]
fn setup_add_passkey_the_password_is_wiped_after_the_call() {
    for added in [true, false] {
        let (mut ui_, log) = fixture(Script {
            passkey_added: added,
            ..Script::default()
        });
        ui_.passkey_password.replace_text(TYPED);
        let mut rt = runtime_at(ui_, 2.0, false);
        assert!(
            !rt.elements()
                .iter()
                .any(|e| e.text.as_deref().is_some_and(|t| t.contains(TYPED))
                    || e.label.as_deref().is_some_and(|l| l.contains(TYPED))),
            "never drawn as text"
        );
        click(&mut rt, "btn-0");
        assert_eq!(*log.borrow(), ["add_passkey"], "added: {added}");
        let field = &ui(&mut rt).passkey_password;
        assert!(field.text.is_empty(), "added: {added}: wiped after the call");
        assert!(field.is_secure(), "added: {added}");
    }
    for leave in [Ui::not_now as fn(&mut Ui), Ui::skip] {
        let (mut ui_, log) = fixture(Script::default());
        ui_.passkey_password.replace_text(TYPED);
        leave(&mut ui_);
        assert_ne!(ui_.step, Step::Passkey);
        assert!(ui_.passkey_password.text.is_empty(), "wiped when step 1 is left");
        assert!(log.borrow().is_empty(), "nothing was sent");
    }
}

#[test]
fn the_compare_view_keeps_tab_inside_and_gives_focus_back_to_compare() {
    let mut rt = runtime("DW-0204");
    click(&mut rt, "btn-0");
    assert_eq!(focused(&rt).as_deref(), Some("cmp-done"));
    let inside = |rt: &Runtime<State>| {
        let key = focused(rt).unwrap_or_default();
        key.starts_with("cmp") || key.starts_with("sheet")
    };
    for _ in 0..40 {
        press(&mut rt, Key::Tab);
        assert!(inside(&rt), "Tab left the compare view: {:?}", focused(&rt));
    }
    press(&mut rt, Key::Escape);
    assert_eq!(count(&rt, "sheet"), 0);
    assert_eq!(focused(&rt).as_deref(), Some("btn-0"), "focus returns to Compare");
}

/// Fix-all 2, item 7a: step 2 asked for "Touch ID" and said "Your Mac's password works if Touch ID doesn't" on a Mac with
/// no Touch ID, and on a Mac with it the second half is not what happens (the way in after a finger is not recognised is
/// the account's password, not the Mac's login). It says what opens the lock on this computer.
#[test]
fn the_lock_step_says_how_the_lock_opens_on_a_computer_with_and_without_touch() {
    let said = |rt: &Runtime<State>| {
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .flat_map(|e| [e.text, e.label])
            .flatten()
            .collect::<Vec<_>>()
            .join("\n")
    };
    {
        let _no_touch = crate::shell::biometrics::force(false);
        let words = said(&runtime("DW-0202"));
        assert!(
            words.contains(&beebeeb_engine::os_words::for_this_os(
                "Ask for your account password when you open the app, so nobody else can look through your files on this PC."
            )),
            "{words}"
        );
        if cfg!(target_os = "macos") {
            assert!(words.contains("Opens with your account password"), "{words}");
        }
        assert!(
            !words.contains("Touch ID") && !words.contains("Windows Hello"),
            "{words}"
        );
        assert!(!words.contains("Your Mac's password"), "{words}");
    }
    let words = said(&runtime("DW-0202"));
    assert!(
        words.contains(&beebeeb_engine::os_words::for_this_os(
            "Ask for Windows Hello when you open the app, so nobody else can look through your files on this PC."
        )),
        "{words}"
    );
    if cfg!(target_os = "macos") {
        assert!(
            words.contains("Your account password works if Touch ID doesn't"),
            "{words}"
        );
        assert!(!words.contains("Your Mac's password"), "{words}");
    }
}
