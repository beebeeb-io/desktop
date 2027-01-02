//! The note 0.8.25 left when it updated to this app (`update-handoff.json`, beside the settings file): the Files window
//! says once that this is the new Beebeeb (`frames::files::protected`), and the note is deleted.
//!
//! [`look`] runs at the start and only sees that it is there; [`take`] reads and deletes it when the window can show
//! the words, so a start in the notification area keeps it for later.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use beebeeb_engine::config::DesktopConfig;
use beebeeb_engine::identity::EngineIdentity;

const NOTE: &str = "update-handoff.json";

static THERE: AtomicBool = AtomicBool::new(false);

fn path(identity: &'static EngineIdentity) -> Option<PathBuf> {
    Some(DesktopConfig::path_for(identity).ok()?.with_file_name(NOTE))
}

pub fn look(identity: &'static EngineIdentity) {
    let there = cfg!(windows) && path(identity).is_some_and(|note| note.is_file());
    THERE.store(there, Ordering::SeqCst);
}

/// Whether the note says that 0.8.x was updated to this very version; true once. A note about another version is old
/// news (somebody who has used the new app since an earlier one): it goes without a word.
pub fn take(identity: &'static EngineIdentity) -> bool {
    if !THERE.swap(false, Ordering::SeqCst) {
        return false;
    }
    let Some(note) = path(identity) else { return false };
    let to = std::fs::read(&note)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|note| note.get("to")?.as_str().map(str::to_string));
    let _ = std::fs::remove_file(&note);
    // A build without a release number (a test build) cannot compare.
    let mine = option_env!("BEEBEEB_RELEASE_VERSION").filter(|version| !version.is_empty());
    to.is_some_and(|to| mine.is_none_or(|mine| mine == to))
}
