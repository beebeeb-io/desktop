//! How long a message at the bottom of the window stays: the open file's, Settings' and Photos'.
//!
//! The clock watches the words that show, so these messages have their time here and nowhere else: who adds a message
//! in one of the three places sets it as the others do, and has nothing to do for its time. A message about words of
//! the person's own that are not saved, and one about something still going on, stays until something takes its place
//! ([`stays`]). Files keeps the time of its own messages (`frames::files::reset::poll`); it only gets its wake here.

use std::time::{Duration, Instant};

use rune::Tx;

use crate::State;
use crate::frames::photos::Toast;
use crate::frames::settings::notifications::UNKNOWN;
use crate::frames::viewers;

/// A message that says something was done.
const SHORT: Duration = Duration::from_secs(4);
/// Moved to Trash, with Undo: as long as in Files.
const WITH_UNDO: Duration = Duration::from_secs(6);
/// A longer sentence, or why something was not done.
const LONG: Duration = Duration::from_secs(8);
/// The wake comes this much after the message's time, so the poll it brings finds the time over.
const PAST: Duration = Duration::from_millis(20);

/// What [`stays`] finds in the words of a message about what the person made and is not (known to be) saved.
const OWN_WORDS: [&str; 8] = [
    "not saved",
    "not confirmed",
    "not taken",
    "unsaved",
    "still kept",
    "still here",
    "still open",
    "read-only",
];

/// The messages that show, each with its time, and the one wake asked for the nearest of them.
#[derive(Default)]
pub(super) struct MessageClock {
    viewer: Shown<String>,
    settings: Shown<String>,
    photos: Shown<Toast>,
    wake: Option<Instant>,
}

/// What shows, and until when (`None`: it stays).
struct Shown<T>(Option<(T, Option<Instant>)>);

impl<T> Default for Shown<T> {
    fn default() -> Self {
        Shown(None)
    }
}

/// What a look at one place found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Now {
    /// Nothing shows, or what shows stays.
    Nothing,
    /// Its time is over: it goes.
    Over,
    Until(Instant),
}

impl<T: PartialEq> Shown<T> {
    /// `shows` is what the place shows now. The same message keeps the time it got when it came.
    fn follow(&mut self, shows: Option<T>, stays: impl Fn(&T) -> Option<Duration>, now: Instant) -> Now {
        let Some(shows) = shows else {
            self.0 = None;
            return Now::Nothing;
        };
        let until = match &self.0 {
            Some((seen, until)) if *seen == shows => *until,
            _ => {
                let until = stays(&shows).map(|time| now + time);
                self.0 = Some((shows, until));
                until
            }
        };
        match until {
            None => Now::Nothing,
            Some(until) if now >= until => {
                self.0 = None;
                Now::Over
            }
            Some(until) => Now::Until(until),
        }
    }
}

/// How long a message with these words stays. `None`: until something takes its place.
pub(super) fn stays(words: &str) -> Option<Duration> {
    // Nothing else ends this one, though it speaks of something going on.
    if words.starts_with("Repairing Beebeeb") {
        return Some(LONG);
    }
    // Something is going on: its end takes its place.
    if words.contains('\u{2026}') {
        return None;
    }
    let lower = words.to_lowercase();
    if OWN_WORDS.iter().any(|own| lower.contains(own)) {
        return None;
    }
    // Settings ends it itself, when the check it speaks of is over.
    if words == UNKNOWN {
        return None;
    }
    let a_refusal = ["Could", "Can", "Not ", "That "].iter().any(|start| words.starts_with(start));
    if a_refusal || words.chars().count() > 40 {
        return Some(LONG);
    }
    Some(SHORT)
}

/// [`stays`] for a message of Photos.
fn photos_stays(toast: &Toast) -> Option<Duration> {
    match toast {
        Toast::Trashed(_) => Some(WITH_UNDO),
        Toast::Left { .. } => Some(LONG),
        Toast::Kept | Toast::NotYet => Some(SHORT),
        Toast::Words(words) => stays(words),
        Toast::Said(words) => stays(words),
    }
}

/// At the end of the shell's poll: a message whose time is over goes, and the window is woken once for the next one
/// that will. `true`: a message went.
pub(super) fn poll(s: &mut State, tx: &mut Tx, now: Instant) -> bool {
    let mut clock = std::mem::take(&mut s.shell.messages);
    let mut went = false;
    let mut nearest: Option<Instant> = None;
    let mut wait_for = |until: Instant| nearest = Some(nearest.map_or(until, |other| other.min(until)));

    let shows = viewers::ui(s).and_then(|ui| ui.toast.clone());
    match clock.viewer.follow(shows, |words| stays(words), now) {
        Now::Nothing => {}
        Now::Until(until) => wait_for(until),
        Now::Over => {
            if let Some(ui) = viewers::ui(s) {
                ui.toast = None;
            }
            went = true;
        }
    }

    // As it is drawn: what was built from figures shows while the other says nothing.
    let shows = s.settings.toast.map(str::to_owned).or_else(|| s.settings.said.clone());
    match clock.settings.follow(shows, |words| stays(words), now) {
        Now::Nothing => {}
        Now::Until(until) => wait_for(until),
        Now::Over => {
            s.settings.toast = None;
            s.settings.said = None;
            went = true;
        }
    }

    match clock.photos.follow(s.photos.toast.clone(), photos_stays, now) {
        Now::Nothing => {}
        Now::Until(until) => wait_for(until),
        Now::Over => {
            s.photos.message_over();
            went = true;
        }
    }

    // Files ends its own message; the window only has to be awake for it.
    if let Some(until) = s.actions.toast_until.filter(|until| *until > now) {
        wait_for(until);
    }

    match nearest.map(|until| until + PAST) {
        None => clock.wake = None,
        // One wake for a message, not one for every frame it shows in.
        Some(at) => {
            if clock.wake.is_none_or(|asked| asked <= now || asked > at) {
                tx.wake_after(at.saturating_duration_since(now));
                clock.wake = Some(at);
            }
        }
    }
    s.shell.messages = clock;
    went
}

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime};

    use super::super::host::Shell;
    use super::super::{registry, state};
    use super::*;

    const ENV: Env = Env {
        system_dark: false,
        scale: 2.0,
    };

    fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    /// The window on the fixture engine. It has no folder reader, so the shell's own poll leaves the clock alone.
    fn window() -> Runtime<State> {
        Runtime::new(state::init_with(Shell::fixture()), registry::view, (1280.0, 800.0), ENV)
    }

    /// One look of the clock at `now`: whether a message went.
    fn look(rt: &mut Runtime<State>, now: Instant) -> bool {
        let mut went = false;
        rt.update(|s, tx| went = poll(s, tx, now));
        went
    }

    #[test]
    fn a_message_stays_by_what_it_says() {
        for (words, time) in [
            ("Saved as version 2", Some(secs(4))),
            ("Saved a copy", Some(secs(4))),
            ("Copied", Some(secs(4))),
            ("Could not open that page", Some(secs(8))),
            ("Repairing Beebeeb in File Explorer\u{2026}", Some(secs(8))),
            ("Saving a copy\u{2026} 40%", None),
            ("Not saved", None),
            ("Not saved. Nothing changed; your edit is still here.", None),
            (
                "Saved as a new file next to this one. What you typed since is not saved yet.",
                None,
            ),
            (UNKNOWN, None),
        ] {
            assert_eq!(stays(words), time, "{words}");
        }
    }

    #[test]
    fn the_same_words_keep_their_time_and_other_words_get_their_own() {
        let start = Instant::now();
        let mut shown = Shown::<String>::default();
        let mut follow = |words: Option<&str>, after: u64| {
            shown.follow(words.map(str::to_owned), |words| stays(words), start + secs(after))
        };
        assert_eq!(follow(Some("Copied"), 0), Now::Until(start + secs(4)));
        assert_eq!(follow(Some("Copied"), 3), Now::Until(start + secs(4)));
        assert_eq!(follow(Some("Renamed"), 3), Now::Until(start + secs(7)));
        // Gone and back: it begins anew.
        assert_eq!(follow(None, 5), Now::Nothing);
        assert_eq!(follow(Some("Renamed"), 6), Now::Until(start + secs(10)));
        assert_eq!(follow(Some("Renamed"), 10), Now::Over);
        assert_eq!(follow(Some("Renamed"), 11), Now::Until(start + secs(15)));
    }

    #[test]
    fn the_messages_of_settings_go_by_themselves() {
        let start = Instant::now();
        let mut rt = window();
        rt.update(|s, _| s.settings.toast = Some("Copied"));
        assert!(!look(&mut rt, start));
        assert!(!look(&mut rt, start + secs(3)));
        assert_eq!(rt.state.settings.toast, Some("Copied"));
        assert!(look(&mut rt, start + secs(4)));
        assert_eq!(rt.state.settings.toast, None);

        rt.update(|s, _| s.settings.said = Some("Freed 2 GB".into()));
        assert!(!look(&mut rt, start + secs(5)));
        assert!(look(&mut rt, start + secs(9)));
        assert_eq!(rt.state.settings.said, None);
    }

    #[test]
    fn a_message_that_something_is_not_saved_stays() {
        let start = Instant::now();
        let mut rt = window();
        rt.update(|s, _| s.settings.said = Some("Not saved".into()));
        assert!(!look(&mut rt, start));
        assert!(!look(&mut rt, start + secs(3600)));
        assert_eq!(rt.state.settings.said.as_deref(), Some("Not saved"));
    }

    #[test]
    fn moved_to_trash_in_photos_goes_after_the_time_for_undo() {
        let start = Instant::now();
        let mut rt = window();
        rt.update(|s, _| s.photos.toast = Some(Toast::Trashed(Vec::new())));
        assert!(!look(&mut rt, start));
        assert!(!look(&mut rt, start + secs(5)));
        assert!(rt.state.photos.toast.is_some());
        assert!(look(&mut rt, start + secs(6)));
        assert_eq!(rt.state.photos.toast, None);
    }
}
