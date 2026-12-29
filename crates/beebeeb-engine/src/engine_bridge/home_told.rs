//! What the account changed or made in a share that ended is in its own files now (`share_home.rs`): the runner's pulse says
//! it once, however many items there were, and Sync history has a line for each.
//!
//! Must not: log a name, a path or an id; tell of an item that is not in the queue yet.

use super::*;
use crate::state_db::NewItemHome;

/// Whether something went to the own files that nobody was told of yet; from now on it is `untold`.
#[cfg(not(test))]
fn set_untold(untold: bool) -> bool {
    static UNTOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    UNTOLD.swap(untold, std::sync::atomic::Ordering::SeqCst)
}

/// The same for each test apart: they run beside each other in one process.
#[cfg(test)]
fn set_untold(untold: bool) -> bool {
    thread_local! {
        static UNTOLD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    UNTOLD.with(|was| was.replace(untold))
}

/// Whether something of a share that ended went to the own files since the last call.
pub(crate) fn take_home_untold() -> bool {
    set_untold(false)
}

/// What one refresh did: `changes` items are own ones now, and `edited` files with a change made in the sync folder go to
/// its top.
pub(super) fn tell_of_a_refresh(changes: usize, edited: usize) {
    if cfg!(windows) && edited > 0 {
        set_untold(true);
    }
    if changes > 0 {
        tracing::info!(
            changes,
            "changes of items that are no longer shared with this account are in its own files now"
        );
    }
}

/// The item `file_id`, called `name`, is an own one at the top level now, with its create in the queue: a line in Sync
/// history, and the person is told.
pub(crate) fn note_home(db: &StateDb, file_id: &str, name: &str) {
    note_home_at(db, file_id, name, now_secs());
}

/// [`note_home`] for the item at `path`, at the time `now`.
fn note_home_at(db: &StateDb, file_id: &str, path: &str, now: i64) {
    let noted = db.record_local_activity(LocalActivityEventInput {
        event_type: LocalActivityKind::TakenHome,
        file_id: Some(file_id.to_string()),
        file_name: path.rsplit('/').next().unwrap_or_default().to_string(),
        rel_path: Some(path.to_string()),
        occurred_at: now,
    });
    if noted.is_err() {
        say_it_has_no_line();
    }
    set_untold(true);
}

fn say_it_has_no_line() {
    tracing::debug!("the line of an item in the account's own files could not be written in the history");
}

impl EngineBridge {
    /// The item `new_id` is an own one now, with its create in the queue: a line in Sync history, and the person is told.
    pub(super) fn tell_it_is_home(&self, new_id: &str, now: i64) {
        match self.db.get_file(new_id) {
            Ok(Some(row)) => return note_home_at(&self.db, &row.file_id, row.path.trim_matches('/'), now),
            Ok(None) => {}
            Err(_) => say_it_has_no_line(),
        }
        set_untold(true);
    }

    /// [`Self::tell_it_is_home`] for those of `homes` that are at their new place. The files that went into one new folder
    /// are one line, the folder's. `told`: the ids of this refresh that have their line.
    pub(super) fn tell_new_items_are_home(&self, homes: &[NewItemHome], told: &mut HashSet<String>, now: i64) {
        for home in homes {
            let row = self.db.get_file(&home.file_id).ok().flatten();
            if row.is_none_or(|row| row.path.trim_matches('/') != home.path) {
                continue;
            }
            let id = home.parent_id.as_ref().unwrap_or(&home.file_id);
            if told.insert(id.clone()) {
                self.tell_it_is_home(id, now);
            }
        }
    }
}
