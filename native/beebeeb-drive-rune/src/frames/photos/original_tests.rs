//! The open photo's Original tab: progress moves the bar, a failure and Stop leave the preview, and a download that failed
//! and an original that came and cannot be shown say so in their own words.

use super::source::{FixturePhotos, OriginalAnswer, PhotoId, board};
use super::{Original, Toast, Ui};

fn harbour() -> PhotoId {
    PhotoId((board::HARBOUR.0 * 1000 + board::HARBOUR.1) as u64)
}

fn open_harbour() -> Ui {
    let mut ui = Ui::new(Box::new(FixturePhotos::new()));
    ui.open_tile(board::HARBOUR.0, board::HARBOUR.1);
    ui
}

#[test]
fn progress_answers_move_the_bar_and_the_last_byte_waits_for_the_decoded_picture() {
    let mut ui = open_harbour();
    ui.show_original();
    ui.original_answered(OriginalAnswer::Progress { id: harbour(), done: 12_400_000, total: 30_900_000 });
    assert_eq!(ui.viewer.as_ref().unwrap().original, Original::Downloading { done: 12_400_000 });
    ui.original_answered(OriginalAnswer::Progress { id: harbour(), done: 30_900_000, total: 30_900_000 });
    assert!(matches!(ui.viewer.as_ref().unwrap().original, Original::Downloading { .. }));
    ui.original_answered(OriginalAnswer::Done(harbour()));
    assert_eq!(ui.viewer.as_ref().unwrap().original, Original::Whole);
}

#[test]
fn a_failed_original_and_stop_leave_the_preview() {
    let mut ui = open_harbour();
    ui.show_original();
    ui.original_answered(OriginalAnswer::Failed(harbour()));
    assert_eq!(ui.viewer.as_ref().unwrap().original, Original::Preview);
    assert!(matches!(ui.toast, Some(Toast::Words(_))));

    ui.toast = None;
    ui.show_original();
    ui.show_preview();
    assert_eq!(ui.viewer.as_ref().unwrap().original, Original::Preview);
    // A progress answer that lands after Stop does not bring the bar back.
    ui.original_answered(OriginalAnswer::Progress { id: harbour(), done: 1, total: 10 });
    assert_eq!(ui.viewer.as_ref().unwrap().original, Original::Preview);
}

/// The viewer's state when the original is here: the Original tab is the one that shows, and no message is up.
#[test]
fn a_shown_original_leaves_the_original_tab_on_and_no_message() {
    let mut ui = open_harbour();
    ui.show_original();
    ui.original_answered(OriginalAnswer::Progress {
        id: harbour(),
        done: 0,
        total: 1_200_000,
    });
    ui.original_answered(OriginalAnswer::Done(harbour()));
    assert_eq!(ui.viewer.as_ref().unwrap().original, Original::Whole);
    assert!(ui.toast.is_none(), "{:?}", ui.toast);
}

/// Run 2 and 3 of the VM lane: the original's bytes arrived and the message said the download failed. A download that did
/// not come says so; an original that came and no picture could be made of says that, and not the other.
#[test]
fn a_download_that_failed_and_an_original_that_cannot_be_shown_say_so_in_their_own_words() {
    let words = |answer: OriginalAnswer| {
        let mut ui = open_harbour();
        ui.show_original();
        ui.original_answered(answer);
        assert_eq!(
            ui.viewer.as_ref().unwrap().original,
            Original::Preview,
            "the preview stays"
        );
        match ui.toast {
            Some(Toast::Words(words)) => words,
            other => panic!("a message was due: {other:?}"),
        }
    };
    let download = words(OriginalAnswer::Failed(harbour()));
    let show = words(OriginalAnswer::CannotShow(harbour()));
    assert!(download.contains("download the original"), "{download}");
    assert!(show.contains("show the original"), "{show}");
    assert!(!show.contains("download"), "{show}");
    assert!(show.contains(beebeeb_engine::device_word!()), "{show}");
    assert_ne!(download, show);
}
