//! A Mac's side of the one press: why an update cannot be installed now, the hand-over to the install service, and
//! what the start after it was told (`--updated-from`, `--update-refused`). The press itself is the parent's: the
//! same download, check, stop of sync and quit as on Windows.
//!
//! - **Asked before anything is stopped** ([`refusal_now`], on the updater's worker: before the download, and again
//!   right before sync stops): where the app runs from, whether its folder can be changed, unsaved edits in an open
//!   document, a save from Finder that has not uploaded, and uploads. Nothing is dropped: the queue stays as it is.
//! - **The service decides** whether the download may replace the app; its refusal comes back as a code
//!   ([`refusal_words`]) while this app still runs, and sync starts again.
//!
//! Must not: log or show a path or a file name; trust a launch argument for more than which fixed words to show.

use std::collections::HashSet;
use std::fs::File;
use std::sync::{Arc, Mutex};

use beebeeb_engine::app::uploads_api::{UploadStands, UploadsRead};
use beebeeb_engine::app::{CredentialStores, Engine, LocalStateRefused};
use beebeeb_engine::finder_setup::launch_location::LaunchLocation;
use beebeeb_engine::state_db::{OperationKind, WaitingRow};

use super::apply::HandOver;
use super::{Presence, log};

pub const NOT_WRITABLE: &str =
    "Beebeeb can’t change its own folder. Download the new version from beebeeb.io/download.";
pub const TRANSLOCATED: &str =
    "Beebeeb runs from a temporary copy. Move it to Applications, open it there, then update.";
pub const DISK_IMAGE: &str = "Beebeeb runs from the disk image. Drag it to Applications, open it there, then update.";
pub const UPLOADING: &str = "Files are still uploading. Press Try again when they are done.";
pub const UPLOADS_PAUSED: &str = "Files wait to upload while sync is paused. Resume sync, then press Try again.";
pub const FINDER_SAVE: &str = "A save from Finder has not uploaded yet. Press Try again once it has.";
pub const UNSAVED: &str = "A document has unsaved changes. Save or close it, then press Try again.";
pub const UNCHECKED: &str = "Beebeeb could not check for unsent files, so it did not update. Press Try again.";
pub const NOT_TRUSTED: &str = "The update did not pass Beebeeb’s check. Download it from beebeeb.io/download.";
pub const NOT_NEWER: &str = "That version is not newer than this one. Nothing was installed.";
/// The board's own line for a failed update.
pub const NOT_INSTALLED: &str = "The update didn't install. Beebeeb still works as before.";
pub const NO_SERVICE: &str = "The update could not start. Press Try again, or download it from beebeeb.io/download.";

/// What a refusal of the install service says, by its stable code (also the value of `--update-refused`).
pub(crate) fn refusal_words(code: &str) -> &'static str {
    match code {
        "bad_archive" | "bad_signature" | "wrong_team" | "wrong_identifier" | "not_notarised" => NOT_TRUSTED,
        "not_newer" => NOT_NEWER,
        "not_writable" => NOT_WRITABLE,
        "translocated" => TRANSLOCATED,
        "disk_image" => DISK_IMAGE,
        "service_unavailable" => NO_SERVICE,
        _ => NOT_INSTALLED,
    }
}

/// An app that runs from a temporary copy or the disk image is not replaced.
pub(crate) fn location_refusal(location: LaunchLocation) -> Option<&'static str> {
    match location {
        LaunchLocation::Translocated => Some(TRANSLOCATED),
        LaunchLocation::DiskImage => Some(DISK_IMAGE),
        LaunchLocation::Applications | LaunchLocation::Elsewhere => None,
    }
}

/// Whether a folder with these permission bits and owners takes a new entry from the user `me` in `groups`. Read from
/// the bits because the App Sandbox answers `access(2)` for itself, not for the install service.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn folder_writable(mode: u32, owner: u32, group: u32, me: u32, groups: &[u32]) -> bool {
    let bit = if me == 0 {
        return true;
    } else if owner == me {
        0o200
    } else if groups.contains(&group) {
        0o020
    } else {
        0o002
    };
    mode & bit != 0
}

/// A save Finder handed over that is still on its way: an upload with a write id, not landed, and not stopped (held,
/// given up or parked: those wait for the person, and stay in the queue across the update).
pub(crate) fn finder_save_waits(rows: &[WaitingRow], parked: &HashSet<String>) -> bool {
    rows.iter().any(|row| {
        row.origin.is_some()
            && matches!(row.kind, OperationKind::UploadVersion | OperationKind::UploadFile)
            && !row.completed
            && !row.paused
            && row.attempts < row.max_attempts
            && !parked.contains(&row.op_id)
    })
}

/// Files that are uploading or waiting to. A stopped upload is not: it stays in the queue for the person.
pub(crate) fn uploads_refusal(read: &UploadsRead) -> Option<&'static str> {
    let waits = read
        .rows
        .iter()
        .any(|row| !matches!(row.stands, UploadStands::Stopped { .. }));
    waits.then_some(if read.paused { UPLOADS_PAUSED } else { UPLOADING })
}

/// What the engine's local state holds back an update for. A state that cannot be read refuses.
fn unsent_refusal<C: CredentialStores>(engine: &Engine<C>) -> Option<&'static str> {
    if !engine.has_session() {
        return None;
    }
    let session = engine.session_turn();
    let state = match engine.local_state() {
        Ok(state) => state,
        Err(refused) => return unread(refused),
    };
    let now = chrono::Utc::now().timestamp();
    let saves = state.with(|db| {
        let rows = db.waiting_rows().ok()?;
        let parked: HashSet<String> = db
            .unsent_changes(0, u32::MAX, now)
            .ok()?
            .items
            .into_iter()
            .filter(|change| change.parked)
            .map(|change| change.id)
            .collect();
        Some(finder_save_waits(&rows, &parked))
    });
    match saves {
        Ok(Some(false)) => {}
        Ok(Some(true)) => return Some(FINDER_SAVE),
        Ok(None) => return Some(UNCHECKED),
        Err(refused) => return unread(refused),
    }
    match engine.uploads_for(session) {
        Ok(read) => uploads_refusal(&read),
        Err(refused) => unread(refused),
    }
}

/// No account's data to read is nothing to wait for; anything else is not known.
fn unread(refused: LocalStateRefused) -> Option<&'static str> {
    match refused {
        LocalStateRefused::SignedOut
        | LocalStateRefused::SessionEnded
        | LocalStateRefused::NothingSynced
        | LocalStateRefused::Unowned
        | LocalStateRefused::OtherAccount => None,
        _ => {
            log(format!("settings: unsent files could not be read ({})", refused.kind()));
            Some(UNCHECKED)
        }
    }
}

/// Why no update may be installed now. `place` answers for the app's own folder, `unsaved` counts open documents with
/// unsaved edits.
pub(crate) fn refusal_now<C: CredentialStores>(
    engine: &Engine<C>,
    place: impl FnOnce() -> Option<&'static str>,
    unsaved: impl FnOnce() -> usize,
) -> Option<&'static str> {
    place()
        .or_else(|| (unsaved() > 0).then_some(UNSAVED))
        .or_else(|| unsent_refusal(engine))
}

/// Where this app runs from, and whether that folder can be changed. The service asks again, and decides.
#[cfg(all(target_os = "macos", not(test)))]
#[allow(unsafe_code)]
pub(crate) fn place_refusal() -> Option<&'static str> {
    use std::os::unix::fs::MetadataExt as _;

    use beebeeb_engine::finder_setup::launch_location;

    if let Some(words) = location_refusal(launch_location::current()) {
        return Some(words);
    }
    let bundle = launch_location::current_bundle_path()?;
    let folder = std::fs::metadata(bundle.parent()?).ok()?;
    let mut groups = [0 as libc::gid_t; 64];
    // SAFETY: a buffer writable for the number of entries given.
    let count = unsafe { libc::getgroups(groups.len() as libc::c_int, groups.as_mut_ptr()) };
    // SAFETY: takes nothing, cannot fail.
    let me = unsafe { libc::geteuid() };
    let groups = &groups[..usize::try_from(count).ok()?];
    // macOS lists at most 16 groups this way: a full list may miss one, so the service is left to say.
    let known = groups.len() < 16 || groups.contains(&folder.gid());
    (known && !folder_writable(folder.mode(), folder.uid(), folder.gid(), me, groups)).then_some(NOT_WRITABLE)
}

/// Hands one archive to the install service: its open file, signature and version. `Err`: the refusal's code.
pub(crate) type Install = Box<dyn FnMut(File, String, String) -> Result<(), &'static str>>;

/// The app's own service (`beebeeb-update-install`). Blocks until the update is checked: the worker's thread.
#[cfg(all(target_os = "macos", not(test)))]
pub(crate) fn service_install() -> Install {
    Box::new(|archive, signature, version| {
        beebeeb_update_install::client::install(beebeeb_update_install::Request {
            archive,
            signature,
            version,
        })
        .map(|_accepted| ())
        .map_err(|refusal| refusal.code())
    })
}

/// The hand-off's start on a Mac: `true` once the service accepted the update, and this app then has to quit.
pub(crate) fn hand_over(presence: Arc<Presence>, mut install: Install) -> HandOver {
    Box::new(move |installer, offer, _stopped| {
        let Ok(archive) = installer.archive() else {
            presence.say(NOT_INSTALLED);
            return false;
        };
        match install(archive, offer.signature.clone(), offer.version.to_string()) {
            Ok(()) => true,
            Err(code) => {
                let words = refusal_words(code);
                // Only a code this build names is logged: never a text of the service's own.
                log(if words == NOT_INSTALLED {
                    "settings: the install service did not install the update".to_string()
                } else {
                    format!("settings: the install service refused the update ({code})")
                });
                presence.say(words);
                false
            }
        }
    })
}

/// What the install service's start of this app said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AfterUpdate {
    /// `--updated-from <version>`: this is the new version.
    Updated,
    /// `--update-refused <code>`: this is the old one, started again.
    Refused(&'static str),
}

static STARTED_AFTER: Mutex<Option<AfterUpdate>> = Mutex::new(None);

/// The launch arguments, as the shell parsed them (`shell::instance::parse_args`).
pub(crate) fn after_update_of(updated_from: Option<&str>, refused: Option<&str>) -> Option<AfterUpdate> {
    match (refused, updated_from) {
        (Some(code), _) => Some(AfterUpdate::Refused(refusal_words(code))),
        (None, Some(_)) => Some(AfterUpdate::Updated),
        (None, None) => None,
    }
}

/// Holds what this start was told, for the Settings source that is made later.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn started_after(updated_from: Option<&str>, refused: Option<&str>) {
    *STARTED_AFTER.lock().unwrap_or_else(|p| p.into_inner()) = after_update_of(updated_from, refused);
}

/// Once.
#[cfg_attr(not(all(target_os = "macos", not(test))), allow(dead_code))]
pub(crate) fn take_started_after() -> Option<AfterUpdate> {
    STARTED_AFTER.lock().unwrap_or_else(|p| p.into_inner()).take()
}
