//! A Mac's side of the one press: why an update cannot be installed now, the hand-over to the install service, and
//! what the start after it was told (`--updated-from`, `--update-refused`). The press itself is the parent's: the
//! same download, check, stop of sync and quit as on Windows.
//!
//! - **Asked before anything is stopped** ([`refusal_now`], on the updater's worker: before the download, and again
//!   right before sync stops): where the app runs from, whether its folder can be changed, unsaved edits in an open
//!   document, and a save from Finder or an upload that is on its way. One that is not ([`at_rest`]) is no reason to
//!   wait. Nothing is dropped: the queue stays as it is.
//! - **The service decides** whether the download may replace the app; its refusal comes back as a code
//!   ([`refusal_words`]) while this app still runs, and sync starts again.
//!
//! Must not: log or show a path or a file name; trust a launch argument for more than which fixed words to show.

use std::collections::HashSet;
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Mutex};

use beebeeb_engine::app::uploads_api::{UploadStands, UploadsRead};
use beebeeb_engine::app::{CredentialStores, Engine, LocalStateRefused};
use beebeeb_engine::finder_setup::launch_location::LaunchLocation;
use beebeeb_engine::state_db::{OperationKind, UnsentChange, WaitingRow};

use super::apply::HandOver;
use super::{Presence, log};

pub const NOT_WRITABLE: &str =
    "Beebeeb can’t change its own folder. Download the new version from beebeeb.io/download.";
pub const TRANSLOCATED: &str =
    "Beebeeb runs from a temporary copy. Move it to Applications, open it there, then update.";
pub const DISK_IMAGE: &str = "Beebeeb runs from the disk image. Drag it to Applications, open it there, then update.";
pub const UPLOADING: &str = "Files are still uploading. Press Try again when they are done.";
pub const FINDER_SAVE: &str = "A save from Finder has not uploaded yet. Press Try again once it has.";
pub use super::UNSAVED;
pub const UNCHECKED: &str = "Beebeeb could not check for unsent files, so it did not update. Press Try again.";
pub const NOT_TRUSTED: &str = "The update did not pass Beebeeb’s check. Download it from beebeeb.io/download.";
pub const NOT_NEWER: &str = "That version is not newer than this one. Nothing was installed.";
pub const NO_SPACE: &str = concat!(
    "There is not enough space on ",
    beebeeb_engine::device_word!(),
    " to install the update. Free up space, then press Try again."
);
/// The new version did not start and the old one could not be put back in its place. Quit comes first: a copy opened
/// while this one runs only brings this one forward.
pub const STUCK: &str = "The update did not install and could not be put back. Quit Beebeeb, download it from beebeeb.io/download, put it in Applications and open it there.";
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
        "no_space" => NO_SPACE,
        "stuck" => STUCK,
        _ => NOT_INSTALLED,
    }
}

/// The refusals another press cannot cure: the card offers the download page instead of "Try again".
pub(crate) fn only_the_page_helps(words: &str) -> bool {
    [NOT_WRITABLE, NOT_TRUSTED, STUCK].contains(&words)
}

/// The app runs from the install service's own folder (`.beebeeb-update-<number>`): the old version, left there when it
/// could not be put back.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn left_aside(bundle: &Path) -> bool {
    bundle.components().any(|part| {
        part.as_os_str()
            .to_str()
            .and_then(|name| name.strip_prefix(".beebeeb-update-"))
            .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
    })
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

/// The queued changes that nothing sends now, by id: parked, held, waiting for their next try after one was refused (the
/// storage is full, the plan has ended) or failed, or behind such an upload of the same file. The queue does not keep
/// which of these a try met. Each stays in `state.db` with its own copy of the bytes, and the start after the update
/// goes on with it.
pub(crate) fn at_rest(changes: &[UnsentChange]) -> HashSet<String> {
    let waits = |change: &UnsentChange| match change.group.as_str() {
        _ if change.parked => false,
        "waiting" | "other_upload" => change.retry_at.is_some(),
        "gave_up" | "folder_in_trash" | "not_marked_synced" => false,
        _ => true,
    };
    // A later upload of a file is not sent before an earlier one that can still run.
    let behind: HashSet<&str> = changes
        .iter()
        .filter(|change| matches!(change.kind, "new_file" | "edit") && waits(change))
        .filter_map(|change| change.file_id.as_deref())
        .collect();
    changes
        .iter()
        .filter(|change| {
            change.parked || waits(change) || change.file_id.as_deref().is_some_and(|file| behind.contains(file))
        })
        .map(|change| change.id.clone())
        .collect()
}

/// A save Finder handed over that is on its way: an upload with a write id, not landed, not stopped (held or given up)
/// and not `passed`: at rest ([`at_rest`]), or a save of the app's own editors.
pub(crate) fn finder_save_waits(rows: &[WaitingRow], passed: &HashSet<String>) -> bool {
    rows.iter().any(|row| {
        row.origin.is_some()
            && matches!(row.kind, OperationKind::UploadVersion | OperationKind::UploadFile)
            && !row.completed
            && !row.paused
            && row.attempts < row.max_attempts
            && !passed.contains(&row.op_id)
    })
}

/// Files that are uploading, or are about to while sync `sends`. A stopped upload and one at rest are not: they stay in
/// the queue across the update.
pub(crate) fn uploads_refusal(read: &UploadsRead, sends: bool, resting: &HashSet<String>) -> Option<&'static str> {
    let on_its_way = read.rows.iter().any(|row| match row.stands {
        UploadStands::Moving { .. } => true,
        UploadStands::Waiting => sends && !resting.contains(&row.change_id),
        UploadStands::Stopped { .. } => false,
    });
    on_its_way.then_some(UPLOADING)
}

/// What the engine's local state holds back an update for. A state that cannot be read refuses.
fn unsent_refusal<C: CredentialStores>(engine: &Engine<C>) -> Option<&'static str> {
    if !engine.has_session() {
        return None;
    }
    let session = engine.session_turn();
    // Paused by the person or to save power, or not running: nothing new is sent, and what waits is there at the next
    // start.
    let sends = engine.is_syncing() && !engine.is_paused() && beebeeb_engine::power::current().is_none();
    let state = match engine.local_state() {
        Ok(state) => state,
        Err(refused) => return unread(refused),
    };
    let now = chrono::Utc::now().timestamp();
    let queue = state.with(|db| {
        let rows = db.waiting_rows().ok()?;
        let resting = at_rest(&db.unsent_changes(0, u32::MAX, now).ok()?.items);
        // An own editor's save is queued as Finder's is: it is among the uploads below, not a save from Finder.
        let passed: HashSet<String> = engine.viewer_own_saves().union(&resting).cloned().collect();
        // Also one whose last try the account refused: it is listed as stopped until this one is answered.
        let being_sent = db.an_upload_is_being_sent().ok()?;
        Some((finder_save_waits(&rows, &passed), being_sent, resting))
    });
    let resting = match queue {
        Ok(Some((true, ..))) if sends => return Some(FINDER_SAVE),
        Ok(Some((_, true, _))) if sends => return Some(UPLOADING),
        Ok(Some((.., resting))) => resting,
        Ok(None) => return Some(UNCHECKED),
        Err(refused) => return unread(refused),
    };
    match engine.uploads_for(session) {
        Ok(read) => uploads_refusal(&read, sends, &resting),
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

    let bundle = launch_location::current_bundle_path();
    if bundle.as_deref().is_some_and(left_aside) {
        return Some(STUCK);
    }
    if let Some(words) = location_refusal(launch_location::current()) {
        return Some(words);
    }
    let bundle = bundle?;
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
                // A fixed line: the service logs its own code.
                log("settings: the install service did not install the update");
                presence.say(refusal_words(code));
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
