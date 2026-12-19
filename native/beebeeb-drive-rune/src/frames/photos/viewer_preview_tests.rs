//! dm-159: the viewer's chip says the stored preview's real size and format, and the older-preview notice says what
//! is wrong and what happens (DW-0605 chip, DW-0608 pill; the notice is undrawn).

use rune::{Env, Runtime};

use super::super::source::{FixturePhotos, OlderPreview, chip_words};
use super::super::{Ui, scene};
use crate::shell::app::{Event, Route, Section};
use crate::{State, init, view};

fn runtime_of(ui: Ui) -> Runtime<State> {
    let mut state = init();
    crate::shell::host::dispatch(&mut state, Event::Navigate(Route::section(Section::Photos)));
    state.photos = ui;
    let mut rt = Runtime::new(state, view, (1278.0, 798.0), Env { system_dark: false, scale: 2.0 });
    rt.on_key = Some(crate::shell::host::on_key);
    rt.frame(0.0);
    rt
}

fn open_with(stored: &str, older: OlderPreview) -> Runtime<State> {
    let mut ui = Ui::new(Box::new(FixturePhotos::new().with_older(stored, older)));
    ui.open_tile(super::super::source::board::HARBOUR.0, super::super::source::board::HARBOUR.1);
    ui.take_intents();
    runtime_of(ui)
}

fn text(rt: &Runtime<State>, key: &str) -> Option<String> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).map(|e| e.text.unwrap_or_default())
}

/// The Make button's words (whichever element of the shared button carries them).
fn make_words(rt: &Runtime<State>) -> Option<String> {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.starts_with("ph-make-preview")))
        .filter_map(|e| e.text)
        .find(|words| words.starts_with("Make"))
}

fn click(rt: &mut Runtime<State>, key: &str) {
    rt.settle_all();
    rt.frame(0.0);
    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect("the button").rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

#[test]
fn the_chip_says_the_stored_previews_size_and_format_or_preview_alone() {
    assert_eq!(chip_words("4K HEIC"), "Preview \u{00B7} 4K HEIC");
    assert_eq!(chip_words("2K JPEG"), "Preview \u{00B7} 2K JPEG");
    assert_eq!(chip_words(""), "Preview", "only the thumbnail shows");
    // On the board's frame (DW-0605) and under a stored 2K JPEG.
    let rt = runtime_of(scene("DW-0605").unwrap());
    assert_eq!(text(&rt, "ph-seg-0-label").as_deref(), Some("Preview \u{00B7} 4K HEIC"));
    assert_eq!(text(&rt, "ph-older-text"), None, "a current preview says nothing");
    let rt = open_with("2K JPEG", OlderPreview::Notice);
    assert_eq!(text(&rt, "ph-seg-0-label").as_deref(), Some("Preview \u{00B7} 2K JPEG"));
}

#[test]
fn the_notice_names_the_settings_size_on_the_make_button_and_another_persons_photo_has_none() {
    for size in ["2K", "4K"] {
        let rt = open_with("1080p JPEG", OlderPreview::Make { size });
        assert_eq!(text(&rt, "ph-older-text").as_deref(), Some("Older preview"));
        assert_eq!(make_words(&rt), Some(format!("Make {size} preview")));
    }
    let rt = open_with("2K JPEG", OlderPreview::Notice);
    assert!(text(&rt, "ph-older-text").is_some_and(|words| words.starts_with("Older preview")));
    assert_eq!(make_words(&rt), None, "the notice only");
    let rt = open_with("2K JPEG", OlderPreview::Making);
    assert!(text(&rt, "ph-older-text").is_some_and(|words| words.contains("being made")));
    assert_eq!(make_words(&rt), None);
}

#[test]
fn pressing_make_starts_the_upgrade_and_the_notice_says_it_is_being_made() {
    let mut rt = open_with("2K JPEG", OlderPreview::Make { size: "4K" });
    click(&mut rt, "ph-make-preview");
    assert!(text(&rt, "ph-older-text").is_some_and(|words| words.contains("being made")));
    assert_eq!(make_words(&rt), None);
}

/// 2026-12-14: a photo with no stored preview and no thumbnail left an EMPTY grey box on the stage. Its original is
/// asked for by itself (once), and until a picture is there the box says why.
#[test]
fn a_photo_with_no_preview_and_no_thumbnail_opens_its_original_and_never_shows_an_empty_box() {
    let mut ui = Ui::new(Box::new(FixturePhotos::new().without_pictures()));
    ui.open_tile(super::super::source::board::HARBOUR.0, super::super::source::board::HARBOUR.1);
    ui.take_intents();
    let id = ui.viewer.as_ref().unwrap().id;
    assert!(ui.open_original_for_empty_stage(), "the original is asked for");
    assert_eq!(ui.take_intents(), vec![super::super::Intent::DownloadOriginal(id)]);
    assert!(!ui.open_original_for_empty_stage(), "once per photo");
    let rt = runtime_of(ui);
    assert_eq!(text(&rt, "ph-empty-words").as_deref(), Some("Opening the photo\u{2026}"));
}

#[test]
fn a_photo_with_no_preview_says_so_in_words_before_its_original_is_asked_for() {
    let mut ui = Ui::new(Box::new(FixturePhotos::new().without_pictures()));
    ui.open_tile(super::super::source::board::HARBOUR.0, super::super::source::board::HARBOUR.1);
    ui.take_intents();
    let rt = runtime_of(ui);
    assert!(text(&rt, "ph-empty-words").is_some_and(|words| words.starts_with("No preview")));
}
