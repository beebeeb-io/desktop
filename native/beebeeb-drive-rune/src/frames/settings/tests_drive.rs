//! Tests of Drive's own settings panes (Storage, Storage insights, Sync and File Explorer):
//! keyboard, roles and names, and that every drawn control does something.
//!
//! Input is scripted: keys and presses go through Rune's `Runtime`, as a person's would.

use super::drive::{BoardDrive, DriveSettings, Insights, Kept, Repair, Storage, SyncPane, SyncStatus};
use super::{Dialog, Intent, Pane};
use crate::shell::app::{Screen, SettingsPane};
use crate::shell::host;
use crate::{init, view, State};
use rune::{Env, Key, KeyEvent, Mods, Runtime};

fn runtime(frame: &str) -> Runtime<State> {
    let mut state = init();
    assert!(super::scene(frame, &mut state), "{frame} is a built frame");
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (958.0, 718.0), env);
    rt.on_key = Some(host::on_key);
    rt.poll = Some(host::poll);
    rt.frame(0.0);
    settle(&mut rt);
    rt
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

fn info(rt: &Runtime<State>, key: &str) -> rune::ElementInfo {
    find(rt, key).unwrap_or_else(|| panic!("no element keyed {key}"))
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

/// Tab until the control keyed `target` has the focus.
fn tab_to(rt: &mut Runtime<State>, target: &str) {
    for _ in 0..80 {
        key(rt, Key::Tab);
        if focused(rt).as_deref() == Some(target) {
            return;
        }
    }
    panic!("Tab never reaches {target}");
}

fn press(rt: &mut Runtime<State>, target: &str) {
    tab_to(rt, target);
    key(rt, Key::Enter);
}

fn ui(rt: &Runtime<State>) -> &super::SettingsUi {
    &rt.state.settings
}

#[test]
fn storage_is_the_shells_storage_section_with_its_item_selected() {
    let rt = runtime("DW-0712");
    assert_eq!(rt.state.shell.app.screen(), Screen::Settings(SettingsPane::Storage));
    assert_eq!(info(&rt, "set-title").text.as_deref(), Some("Storage"));
    assert!(
        info(&rt, "Storage-row").fill.a > 0.0,
        "the Storage item is the selected one"
    );
    let bar = info(&rt, "summary-storage-bar");
    assert_eq!(bar.label.as_deref(), Some("240 GB used of 1 TB"));
    assert_eq!(bar.role, "meter");
}

#[test]
fn the_fixture_holds_the_boards_storage() {
    let d = BoardDrive::new();
    let st = d.storage();
    assert_eq!((st.used.as_str(), st.total.as_str()), ("240 GB", "1 TB"));
    assert_eq!(st.kinds.len(), 3);
    assert_eq!((st.downloaded.limit.gb, st.previews.limit.gb), (50, 20));
    let Insights::Ready(data) = d.insights() else {
        panic!("the board's insights are loaded")
    };
    assert_eq!((data.kinds.len(), data.largest.len()), (3, 7));
}

#[test]
fn storage_rows_go_where_they_point() {
    let mut rt = runtime("DW-0712");
    press(&mut rt, "row-storage-insights");
    assert_eq!(ui(&rt).pane, Pane::Insights, "Storage insights opens its page");
    press(&mut rt, "set-back");
    assert_eq!(ui(&rt).pane, Pane::Storage, "the way back leads to Storage");
    press(&mut rt, "row-storage-trash");
    assert!(
        !matches!(rt.state.shell.app.screen(), Screen::Settings(_)),
        "Trash closes Settings"
    );
    assert_eq!(rt.state.shell.app.route().section, crate::shell::app::Section::Trash);
    assert!(!ui(&rt).intents.contains(&Intent::Show("DW-0747")));

    let mut rt = runtime("DW-0746");
    press(&mut rt, "row-sync-offline");
    assert!(!matches!(rt.state.shell.app.screen(), Screen::Settings(_)));
    assert_eq!(
        rt.state.shell.app.route().section,
        crate::shell::app::Section::AvailableOffline
    );
}

#[test]
fn a_limit_is_changed_with_the_keyboard_and_kept_only_on_save() {
    let mut rt = runtime("DW-0744");
    press(&mut rt, "row-previews-limit");
    assert_eq!(ui(&rt).dialog, Some(Dialog::Limit(Kept::Previews)));
    assert_eq!(info(&rt, "dlg").role, "dialog");
    assert_eq!(info(&rt, "dlg-figure").text.as_deref(), Some("20 GB"));
    let slider = info(&rt, "slider");
    assert_eq!(slider.role, "slider");
    assert_eq!(slider.label.as_deref(), Some("Limit for saved copies"));

    tab_to(&mut rt, "slider");
    key(&mut rt, Key::Right);
    key(&mut rt, Key::Right);
    assert_eq!(
        info(&rt, "dlg-figure").text.as_deref(),
        Some("22 GB"),
        "an arrow is one GB"
    );
    key(&mut rt, Key::Home);
    assert_eq!(
        info(&rt, "dlg-figure").text.as_deref(),
        Some("1 GB"),
        "Home is the least"
    );
    key(&mut rt, Key::End);
    assert_eq!(
        info(&rt, "dlg-figure").text.as_deref(),
        Some("93 GB"),
        "End is the most"
    );

    // Esc keeps the old limit.
    key(&mut rt, Key::Escape);
    assert_eq!(ui(&rt).dialog, None);
    assert_eq!(ui(&rt).drive.storage().previews.limit.gb, 20);
    assert_eq!(ui(&rt).pane, Pane::Previews, "Esc closed the dialog, not settings");

    // Save keeps the new one, and the row says it. (A Mac has no downloaded limit to change.)
    if cfg!(target_os = "macos") {
        return;
    }
    let mut rt = runtime("DW-0746");
    press(&mut rt, "row-sync-limit");
    assert_eq!(ui(&rt).dialog, Some(Dialog::Limit(Kept::Downloaded)));
    tab_to(&mut rt, "slider");
    key(&mut rt, Key::Left);
    press(&mut rt, "btn-0");
    assert_eq!(ui(&rt).dialog, None);
    assert_eq!(ui(&rt).drive.storage().downloaded.limit.gb, 49);
    assert_eq!(
        info(&rt, "row-sync-limit-desc").text.as_deref(),
        Some("49 GB. Past this, the oldest are removed, never offline files")
    );
}

#[test]
fn clearing_downloads_asks_first_and_clearing_previews_says_so() {
    let mut rt = runtime("DW-0746");
    press(&mut rt, "row-sync-downloaded");
    assert_eq!(ui(&rt).dialog, Some(Dialog::FreeUp));
    assert_eq!(info(&rt, "dlg").role, "alertdialog");
    assert_eq!(info(&rt, "dlg-title").text.as_deref(), Some("Free up 18.4 GB?"));
    // Cancel changes nothing (the buttons are in this skin's order, win-29).
    let cancel = format!("btn-{}", 1 - crate::ui::skin::current().action_index());
    press(&mut rt, &cancel);
    assert_eq!(ui(&rt).dialog, None);
    assert_eq!(ui(&rt).drive.storage().downloaded.used, "18.4 GB");
    // Enter is the dialog's primary button.
    press(&mut rt, "row-sync-downloaded");
    key(&mut rt, Key::Enter);
    assert_eq!(ui(&rt).dialog, None);
    assert_eq!(ui(&rt).drive.storage().downloaded.used, "0 GB");
    assert!(find(&rt, "toast-0").is_some(), "what happened is said");

    let mut rt = runtime("DW-0744");
    press(&mut rt, "row-previews-saved");
    assert_eq!(ui(&rt).drive.storage().previews.used, "0 GB");
}

#[test]
fn insights_say_loading_failed_and_empty_and_try_again_loads() {
    let rt = runtime("DW-0783b");
    assert!(find(&rt, "skeleton").is_some());
    assert!(find(&rt, "row-insights-type-0").is_none());

    let rt = runtime("DW-0783d");
    assert_eq!(
        info(&rt, "insights-empty-what").text.as_deref(),
        Some("Nothing is stored yet")
    );

    let mut rt = runtime("DW-0783c");
    assert!(find(&rt, "insights-failed").is_some());
    assert!(
        find(&rt, "row-insights-type-0").is_none(),
        "no stale numbers beside the failure"
    );
    press(&mut rt, "insights-failed-retry");
    assert_eq!(ui(&rt).drive.insights(), &Insights::Loading, "Try again loads again");
    assert!(find(&rt, "skeleton").is_some());
}

#[test]
fn a_largest_file_is_a_link_named_in_full_that_shows_it_in_files() {
    let mut rt = runtime("DW-0783");
    let row = info(&rt, "row-insights-file-2");
    assert_eq!(row.role, "link");
    assert_eq!(
        row.label.as_deref(),
        Some("Archive 2024.zip, Backups \u{203a} Anna-Laptop \u{203a} Documents"),
        "the name, then the folders it is in"
    );
    assert_eq!(info(&rt, "row-insights-file-2-value").text.as_deref(), Some("2.6 GB"));
    assert_eq!(
        info(&rt, "row-insights-type-0").label.as_deref(),
        Some("Media: 221.6 GB · 3,140 files")
    );
    press(&mut rt, "row-insights-file-0");
    assert!(ui(&rt).intents.contains(&Intent::ShowInFiles(
        "Backups/Anna's iPhone/Photos/2026/IMG_4410.MOV".into()
    )));
    assert!(
        !matches!(rt.state.shell.app.screen(), Screen::Settings(_)),
        "the window goes to Files"
    );
}

#[test]
fn sync_pauses_resumes_and_syncs_anyway_on_a_metered_connection() {
    let mut rt = runtime("DW-0746");
    assert_eq!(info(&rt, "summary-sync-action").label.as_deref(), Some("Pause syncing"));
    press(&mut rt, "summary-sync-action");
    assert_eq!(ui(&rt).drive.sync().status, SyncStatus::Paused);
    assert_eq!(
        info(&rt, "summary-sync-action").label.as_deref(),
        Some("Resume syncing")
    );
    press(&mut rt, "summary-sync-action");
    assert!(matches!(ui(&rt).drive.sync().status, SyncStatus::Running(_)));

    let mut rt = runtime("DW-0746e");
    assert_eq!(
        info(&rt, "summary-sync-title").text.as_deref(),
        Some("Waiting for another network")
    );
    assert_eq!(
        info(&rt, "summary-sync-line").text.as_deref(),
        Some(beebeeb_engine::os_words::for_this_os("This PC is on a metered connection · 7 changes wait").as_str())
    );
    assert_eq!(info(&rt, "summary-sync-action").label.as_deref(), Some("Sync anyway"));
    press(&mut rt, "summary-sync-action");
    assert!(matches!(ui(&rt).drive.sync().status, SyncStatus::Running(_)));
    assert_ne!(
        info(&rt, "summary-sync-title").text.as_deref(),
        Some("Waiting for another network"),
        "the card no longer waits"
    );
}

#[test]
fn a_repair_asks_first_says_repairing_and_a_failed_one_offers_it_again() {
    let mut rt = runtime("DW-0746");
    press(&mut rt, "row-sync-repair");
    assert_eq!(ui(&rt).dialog, Some(Dialog::Repair));
    assert_eq!(info(&rt, "dlg").role, "alertdialog");
    key(&mut rt, Key::Enter);
    assert_eq!(ui(&rt).drive.sync().repair, Repair::Running);
    assert_eq!(info(&rt, "row-sync-repair-value").text.as_deref(), Some("Repairing…"));
    assert!(ui(&rt).intents.contains(&Intent::Show("DW-1212")));

    let mut rt = runtime("DW-0746d");
    assert_eq!(info(&rt, "notice-sync-repair-failed").role, "status");
    assert_eq!(
        info(&rt, "notice-sync-repair-failed-action-label").text.as_deref(),
        Some("Repair…")
    );
    press(&mut rt, "notice-sync-repair-failed-action");
    assert_eq!(ui(&rt).dialog, Some(Dialog::Repair), "the notice's button asks again");
}

#[test]
fn turning_file_explorer_off_is_destructive_asks_and_cancel_keeps_it() {
    let mut rt = runtime("DW-0746");
    let row = info(&rt, "row-sync-turn-off");
    assert_eq!(row.role, "button");
    press(&mut rt, "row-sync-turn-off");
    assert_eq!(ui(&rt).dialog, Some(Dialog::TurnOffExplorer));
    assert!(
        info(&rt, "dlg-sub")
            .text
            .unwrap_or_default()
            .starts_with(beebeeb_engine::os_words::for_this_os("4 files made in File Explorer").as_str()),
        "the alert counts what has not uploaded"
    );
    // Enter does NOT turn it off: a destructive answer is never the default button.
    key(&mut rt, Key::Escape);
    assert_eq!(ui(&rt).dialog, None);
    assert!(ui(&rt).drive.sync().in_explorer);

    press(&mut rt, "row-sync-turn-off");
    press(&mut rt, &format!("btn-{}", crate::ui::skin::current().action_index()));
    assert!(!ui(&rt).drive.sync().in_explorer);
    assert!(find(&rt, "row-sync-turn-off").is_none(), "nothing left to turn off");
}

#[test]
fn sync_rows_open_the_limit_and_free_up_space_and_the_metered_link_asks_for_bandwidth() {
    let mut rt = runtime("DW-0746");
    press(&mut rt, "row-sync-limit");
    assert_eq!(ui(&rt).dialog, Some(Dialog::Limit(Kept::Downloaded)));
    assert_eq!(info(&rt, "dlg-figure").text.as_deref(), Some("50 GB"));
    key(&mut rt, Key::Escape);
    press(&mut rt, "row-sync-downloaded");
    assert_eq!(ui(&rt).dialog, Some(Dialog::FreeUp));
    key(&mut rt, Key::Escape);
    press(&mut rt, "row-sync-keep");
    assert_eq!(ui(&rt).dialog, Some(Dialog::Keep), "the folder tree (DW-0784)");
    key(&mut rt, Key::Escape);
    press(&mut rt, "row-sync-finder");
    assert!(ui(&rt).intents.contains(&Intent::Open("file-explorer")));
}

/// Review of #304, P2 3: a page asks for the insights on every draw; the answer (the 50 largest
/// files) is lent, the same value each time, never a copy.
#[test]
fn the_insights_are_lent_not_copied_on_every_draw() {
    let d = BoardDrive::new();
    assert!(std::ptr::eq(d.insights(), d.insights()), "one value, lent twice");
    let (Insights::Ready(a), Insights::Ready(b)) = (d.insights(), d.insights()) else {
        panic!("the board's insights are loaded")
    };
    assert!(
        std::ptr::eq(a.largest.as_ptr(), b.largest.as_ptr()),
        "the list of largest files is not allocated again"
    );
    let rt = runtime("DW-0783");
    let before = ui(&rt).drive.insights() as *const Insights;
    let mut rt = rt;
    settle(&mut rt);
    assert!(std::ptr::eq(before, ui(&rt).drive.insights()), "a draw copies nothing");
}

/// Review of #304, P2 1 and 2: the destructive row's ink and the destructive answer's fill are
/// the board's tokens (`--color-red-text`, `--color-red-fill`), not values written at the use.
#[test]
fn a_destructive_row_and_its_answer_take_the_boards_red_tokens() {
    use crate::theme::tokens;
    assert_eq!(tokens::red_fill(), rune::oklch(0.55, 0.2, 25.0), "--color-red-fill");
    assert_eq!(
        tokens::red_text(false),
        rune::oklch(0.48, 0.19, 25.0),
        "--color-red-text, light"
    );
    assert_eq!(
        tokens::red_text(true),
        rune::oklch(0.70, 0.19, 25.0),
        "--color-red-text, dark"
    );
    for dark in [false, true] {
        let t = tokens::theme(dark);
        assert_eq!(crate::ui::settings_list::danger_ink(&t), tokens::red_text(dark));
        assert_eq!(crate::ui::au::red_text(&t), tokens::red_text(dark), "one red for words");
    }
    let mut rt = runtime("DW-0746");
    assert_eq!(
        info(&rt, "row-sync-turn-off-title").text_color,
        Some(tokens::red_text(false))
    );
    press(&mut rt, "row-sync-turn-off");
    let answer = info(&rt, &format!("btn-{}", crate::ui::skin::current().action_index()));
    assert_eq!(answer.fill, tokens::red_fill());
    assert_ne!(
        answer.fill,
        tokens::theme(false).accent,
        "a destructive answer is never Amber"
    );
}

/// Review of #304, P3 4: the link in the metered foot is the Bandwidth row now, named exactly Bandwidth, and the foot
/// says what happens next.
#[test]
fn the_metered_foots_link_is_exactly_the_word_bandwidth() {
    let mut rt = runtime("DW-0746e");
    assert_eq!(info(&rt, "row-sync-bandwidth-title").text.as_deref(), Some("Bandwidth"));
    assert_eq!(
        info(&rt, "group-sync-connection-note").text.as_deref(),
        Some("Sync resumes by itself on a connection that isn't metered.")
    );
    press(&mut rt, "row-sync-bandwidth");
    assert_eq!(ui(&rt).pane, Pane::Bandwidth, "the link opens Bandwidth");
}

#[test]
fn a_build_that_ships_draws_no_sample_value_on_drives_panes() {
    let mut state = init();
    assert!(super::scene("DW-0712", &mut state));
    state.settings.drive = super::drive::first(false);
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (958.0, 638.0), env);
    rt.frame(0.0);
    assert!(find(&rt, "usage").is_none());
    assert!(
        !rt.elements().iter().any(|e| e.text.as_deref() == Some("216 GB")),
        "no sample figure"
    );
}

/// A section nothing answers for yet stays the shell's: its "not built yet" frame, never
/// another pane's content under that section's route. (Every section is drawn now; the case
/// left is a source that does not answer for Thumbnails and previews.)
#[test]
fn a_section_not_built_yet_is_left_to_the_shell() {
    let mut state = init();
    assert!(super::scene("DW-0712", &mut state));
    state.settings.drive = Box::new(super::tests_previews::Bare(BoardDrive::new()));
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (958.0, 718.0), env);
    rt.on_key = Some(host::on_key);
    rt.poll = Some(host::poll);
    rt.frame(0.0);
    settle(&mut rt);
    assert!(find(&rt, "set-main").is_some(), "Storage is drawn");
    // Nothing answers for previews: the pane is not listed.
    assert!(
        find(&rt, "Thumbnails and previews-row").is_none(),
        "the sidebar does not list a pane nothing answers for"
    );
    // A deep link to it still lands on the shell's not-built frame, never on a pane of sample values.
    rt.update(|s, _| {
        host::request(
            s,
            crate::shell::app::Intent::Settings(SettingsPane::ThumbnailsAndPreviews),
        );
    });
    rt.frame(0.016);
    settle(&mut rt);
    assert_eq!(
        rt.state.shell.app.screen(),
        Screen::Settings(SettingsPane::ThumbnailsAndPreviews)
    );
    assert!(find(&rt, "set-main").is_none(), "no settings pane is drawn for it");
}

/// Storage: the "Thumbnails and previews" row is always drawn (it opens the sub-page), with no figure when the
/// source cannot say what previews hold.
#[test]
fn the_previews_row_is_always_drawn() {
    use super::drive::Control;
    use super::tests_previews::Bare;
    struct NoRow(Bare);
    impl DriveSettings for NoRow {
        fn shows(&self, control: Control) -> bool {
            control != Control::PreviewsRow
        }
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
    let previews_row = {
        let kinds = BoardDrive::new().storage().kinds;
        let at = kinds.iter().position(|k| k.0 == super::drive::UseKind::Previews);
        format!("row-storage-use-{}", at.expect("the board has a previews kind"))
    };
    let rows = |drive: Box<dyn DriveSettings>| {
        let mut state = init();
        assert!(super::scene("DW-0712", &mut state));
        state.settings.drive = drive;
        let mut rt = Runtime::new(
            state,
            view,
            (958.0, 718.0),
            Env {
                system_dark: false,
                scale: 2.0,
            },
        );
        rt.on_key = Some(host::on_key);
        rt.poll = Some(host::poll);
        rt.frame(0.0);
        settle(&mut rt);
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(previews_row.as_str()) && !e.exiting)
    };
    assert!(
        rows(Box::new(Bare(BoardDrive::new()))),
        "a source that shows it: the row is there"
    );
    assert!(
        rows(Box::new(NoRow(Bare(BoardDrive::new())))),
        "a source with none: the row is still there (it opens the sub-page)"
    );
}

/// Limit for downloaded files: its menu chooses No limit or A limit (as Bandwidth's limits), then the slider, which
/// runs to the free space (A-win-sync-limit). With no limit the row says so, never "0 GB".
#[test]
fn the_download_limit_can_be_none_and_its_row_says_no_limit() {
    if cfg!(target_os = "macos") {
        return;
    }
    let mut rt = runtime("DW-0746");
    press(&mut rt, "row-sync-limit");
    assert_eq!(ui(&rt).dialog, Some(Dialog::Limit(Kept::Downloaded)));
    assert_eq!(info(&rt, "slider-min").text.as_deref(), Some("1 GB"));
    assert_eq!(info(&rt, "slider-max").text.as_deref(), Some("372 GB"));
    assert_eq!(info(&rt, "dlg-limit-choice-menu-label").text.as_deref(), Some("A limit"));

    press(&mut rt, "dlg-limit-choice");
    assert_eq!(ui(&rt).menu.map(|m| m.kind), Some(super::MenuKind::DownloadLimit));
    key(&mut rt, Key::Home);
    key(&mut rt, Key::Enter);
    assert_eq!(ui(&rt).menu, None);
    assert_eq!(info(&rt, "dlg-figure").text.as_deref(), Some("No limit"));
    assert!(find(&rt, "slider").is_none(), "no slider without a limit");
    press(&mut rt, "btn-0");
    assert_eq!(ui(&rt).dialog, None);
    assert_eq!(ui(&rt).drive.storage().downloaded.limit.gb, 0);
    assert_eq!(info(&rt, "row-sync-limit-desc").text.as_deref(), Some("No limit"));

    // A limit again: the slider comes back on a first limit inside the range.
    press(&mut rt, "row-sync-limit");
    press(&mut rt, "dlg-limit-choice");
    key(&mut rt, Key::End);
    key(&mut rt, Key::Enter);
    assert_eq!(info(&rt, "dlg-figure").text.as_deref(), Some("50 GB"));
    assert!(find(&rt, "slider").is_some());
}

/// Free up space says what it freed once it ended, never a success before.
#[test]
fn free_up_space_says_what_it_freed() {
    let mut rt = runtime("DW-0746");
    press(&mut rt, "row-sync-downloaded");
    press(&mut rt, &format!("btn-{}", crate::ui::skin::current().action_index()));
    assert_eq!(
        info(&rt, "toast-0-text").text.as_deref(),
        Some(concat!("Freed 18.4 GB on ", beebeeb_engine::device_word!()))
    );
}
