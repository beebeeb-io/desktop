//! The notification when files only you can open yet sit in a folder you share (DW-0531):
//! one question per batch, without names, and its click opens the question in the Beebeeb
//! window. The words are fixed here; the shell's platform layer shows them (`notice_rules`,
//! `windows_toast`, `macos_notify` do not know this kind by name: the shell passes a
//! `HostMessage::Notice` built from these words).
//!
//! Must not: name a folder, a person, a file or an address. Holds no token, key or link.

#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, Ordering};

/// The notification's title.
pub const TITLE: &str = "You added something to a folder you share";
/// Its line: no folder name, no file name, no person.
pub const BODY: &str = "The others can't open it yet. Open Beebeeb if you want to share it.";
/// Settings' line for this kind of notification.
pub const SETTING_WORDS: &str = "When a file changed in two places, or isn't shared yet";

/// Whether a click on the notification asked for the question to open.
static CLICKED: AtomicBool = AtomicBool::new(false);

/// One question per batch: raised when the first folder with files only you can open shows up,
/// and not again until there is nothing left to ask (`folders` back to 0). `busy`: a question
/// is already open, so no notification stands over it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnlyYoursNotice {
    shown: bool,
}

impl OnlyYoursNotice {
    /// The window's poll: whether to show the notification now. One per batch.
    pub fn due(&mut self, folders: usize, busy: bool) -> bool {
        if folders == 0 {
            self.shown = false;
            return false;
        }
        if busy || self.shown {
            return false;
        }
        self.shown = true;
        true
    }

    /// Folders went back to none (everything was shared or the question was answered): the next
    /// batch may raise its notification again.
    pub fn clear(&mut self) {
        self.shown = false;
    }

    /// Whether this notification was shown in the current batch.
    pub fn was_shown(&self) -> bool {
        self.shown
    }
}

/// A click on the notification: the window takes it and opens the question (`take_click`).
pub fn click() {
    CLICKED.store(true, Ordering::SeqCst);
}

/// Whether a click is waiting; once: the window opens the question and clears it.
pub fn take_click() -> bool {
    CLICKED.swap(false, Ordering::SeqCst)
}

/// The words the notification shows: title and body, no names.
pub fn words() -> (&'static str, &'static str) {
    (TITLE, BODY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_notification_per_batch_and_none_while_a_question_is_open() {
        let mut notice = OnlyYoursNotice::default();
        assert!(!notice.due(0, false));
        assert!(notice.due(2, false), "the first folder asks once");
        assert!(!notice.due(2, false), "not a second time in the same batch");
        assert!(!notice.due(3, true), "nothing over an open question");
        notice.clear();
        assert!(notice.due(1, false), "a new batch asks again");
        assert!(!notice.due(0, false));
        assert!(notice.due(1, false));
    }

    #[test]
    fn a_click_is_taken_once() {
        let _ = take_click();
        click();
        assert!(take_click());
        assert!(!take_click());
    }
}
