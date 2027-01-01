//! A save made in the app reaches Finder at the save, with and without a connection, not at the next tick.
//!
//! The save's bytes are in the queue and its row names them before [`a_save_is_stored`] is called, so what Finder reads
//! after the signal is the save. The item is owed first, as every change a command could not tell
//! ([`owe_working_set_signal`]); one step on the runtime then takes it out of that debt, under the debt's own lock, and
//! hands it to the thread that tells Finder ([`crate::file_provider_port::tell_finder`]). Whoever takes it first tells
//! it, this step or the tick, so a save is told once. A signal macOS did not take is owed again, for the tick.
//!
//! Only where there is a Finder (and in the tests). Never waits. Must not: log an id, a name or a path.

use std::sync::{Mutex, MutexGuard};

#[cfg(not(any(test, feature = "test-support")))]
use super::owe_working_set_signal;
#[cfg(any(test, not(feature = "test-support")))]
use super::working_set_signal::COMMAND_OWED_SIGNAL;
use crate::file_provider_port::{FinderTell, tell_finder};

/// How long the saves after a first one are gathered into its signal.
#[cfg(not(any(test, feature = "test-support")))]
const GATHER: std::time::Duration = std::time::Duration::from_secs(1);

/// The items saved since the last signal of a save.
#[cfg(not(any(test, feature = "test-support")))]
static SAVED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The item `file_id` was saved here: its bytes are stored and its row says so. Finder is told within about a second,
/// once for all the saves of that second. Returns at once. A test build tells it here, on the caller's thread, to the
/// port that thread was given, with lists of this call alone.
pub(crate) fn a_save_is_stored(runtime: &tokio::runtime::Handle, file_id: &str) {
    #[cfg(not(any(test, feature = "test-support")))]
    {
        owe_working_set_signal(&[file_id.to_string()]);
        note(&SAVED, file_id);
        runtime.spawn(async {
            tokio::time::sleep(GATHER).await;
            tell(&SAVED, &COMMAND_OWED_SIGNAL);
        });
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        let _ = runtime;
        let (saved, owed) = (Mutex::default(), Mutex::default());
        note(&saved, file_id);
        note(&owed, file_id);
        tell(&saved, &owed);
    }
}

fn note(saved: &Mutex<Vec<String>>, file_id: &str) {
    let mut saved = lock(saved);
    if !saved.iter().any(|id| id == file_id) {
        saved.push(file_id.to_string());
    }
}

/// One signal for the items of `saved` that are still in `owed`. None is left there: an earlier step or the tick took
/// them, and nothing is sent.
fn tell(saved: &Mutex<Vec<String>>, owed: &Mutex<Vec<String>>) {
    let ids = take_still_owed(saved, owed);
    if ids.is_empty() {
        return;
    }
    // The working set alone: the save's folder lists the same items. A refused signal is owed again by the teller.
    tell_finder(FinderTell {
        working_set: true,
        ids,
        containers: Vec::new(),
    });
}

/// The items of `saved` that are still in `owed`, taken out of both. What others owe stays.
fn take_still_owed(saved: &Mutex<Vec<String>>, owed: &Mutex<Vec<String>>) -> Vec<String> {
    let saved = std::mem::take(&mut *lock(saved));
    if saved.is_empty() {
        return Vec::new();
    }
    let mut owed = lock(owed);
    let (taken, left) = std::mem::take(&mut *owed)
        .into_iter()
        .partition(|id| saved.contains(id));
    *owed = left;
    taken
}

fn lock(ids: &Mutex<Vec<String>>) -> MutexGuard<'_, Vec<String>> {
    ids.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::file_provider_port::{BusyGatePort, FinderCopiesPort, with_port};

    /// The two lists of a test of its own: the ones of the process are shared with every other test.
    fn lists(saved: &[&str], owed: &[&str]) -> (Mutex<Vec<String>>, Mutex<Vec<String>>) {
        let of = |ids: &[&str]| Mutex::new(ids.iter().map(|id| id.to_string()).collect());
        (of(saved), of(owed))
    }

    #[test]
    fn a_save_is_told_without_a_tick_and_what_others_owe_stays() {
        let (saved, owed) = lists(&["finder-now-a"], &["other", "finder-now-a"]);
        let port = Arc::new(FinderCopiesPort::default());
        with_port(port.clone(), || tell(&saved, &owed));
        assert_eq!(port.signals(), 1);
        assert_eq!(*lock(&owed), ["other"], "the save is paid, the rest is the tick's");
    }

    #[test]
    fn two_saves_before_the_signal_are_one_signal() {
        let (saved, owed) = lists(&[], &["finder-now-b", "finder-now-c"]);
        for id in ["finder-now-b", "finder-now-c", "finder-now-b"] {
            note(&saved, id);
        }
        let port = Arc::new(FinderCopiesPort::default());
        with_port(port.clone(), || {
            tell(&saved, &owed);
            // The step the second save started finds nothing left.
            tell(&saved, &owed);
        });
        assert_eq!(port.signals(), 1);
        assert!(lock(&owed).is_empty());
    }

    #[test]
    fn a_save_the_tick_took_is_not_told_again() {
        let (saved, owed) = lists(&["finder-now-d"], &["other"]);
        let port = Arc::new(FinderCopiesPort::default());
        with_port(port.clone(), || tell(&saved, &owed));
        assert_eq!(port.signals(), 0);
        assert_eq!(*lock(&owed), ["other"]);
    }

    #[test]
    fn a_refused_signal_stays_owed_for_the_tick() {
        const ID: &str = "finder-now-refused";
        let (saved, owed) = lists(&[ID], &[ID]);
        let busy = Arc::new(BusyGatePort::default());
        with_port(busy.clone(), || tell(&saved, &owed));
        assert!(busy.asked() > 0, "it was tried");
        assert!(lock(&COMMAND_OWED_SIGNAL).iter().any(|id| id == ID), "the next tick gives it");
    }
}
