//! What the open viewer asked of the shell (`frames::viewers::Intent`), taken by the poll. SaveCopy and DownloadTo go
//! to `viewer_save`. Every press here acts on the OPEN file only; the Files window's own selection is not read.
//! Office(..) is taken while an editor runs on the open document (a refusal, said as one) and NewDocument opens the
//! New document dialog in the folder shown; OpenInAnotherApp and CreateFile are not this file's (`false`).
//!
//! The failed-open route (dm-73) is here too: a file a list handed to another app that did not open gets its page
//! (the reason, Open with, Show in Finder), never a toast alone ([`open_failed`], [`open_failed_later`]). Files
//! takes this route on a Mac; on Windows a failed open keeps its toast with Try again.

use rune::Tx;

use crate::State;
use crate::frames::files::source::{Action, ActionError};
use crate::frames::files::{MenuKind, Toast};
use crate::frames::viewers::source::{Body, Origin};
use crate::frames::viewers::unsupported::{self, Note, UnsupportedReason};
use crate::frames::viewers::{self, Intent};
use crate::source::DriveItem;

#[cfg(test)]
#[path = "viewer_intents_tests.rs"]
mod tests;

/// Takes `intent`; `false`: nothing takes it yet (the router then shows "Not built yet: <what>" where it has a name).
pub fn take(s: &mut State, tx: &mut Tx, intent: Intent) -> bool {
    match intent {
        Intent::SaveCopy | Intent::DownloadTo => return super::viewer_save::take(s, tx, intent),
        Intent::Office(_) => return office_command(s),
        Intent::Slide(cmd) => {
            crate::frames::office::edit::slide::run_command(s, cmd);
            return true;
        }
        Intent::NewDocument(kind) => {
            let folder = s.listing.folder.id.clone();
            crate::frames::office::edit::new_document::open(s, tx, Some(kind), folder);
            return true;
        }
        // Not this file's: a dialog of the viewer's own, or a thing the viewer's source already did.
        Intent::OpenInAnotherApp | Intent::CreateFile { .. } => return false,
        _ => {}
    }
    let Some(item) = open_item(s) else {
        return false;
    };
    match intent {
        Intent::Share => share(s, item),
        Intent::VersionHistory => {
            if !s.begin_versions_for(item) {
                say(s, "Version history is for files only".into());
            }
        }
        Intent::Trash => trash(s, tx, item),
        Intent::Rename => rename(s, tx, item),
        Intent::Edit => {
            let why = why_not_edit(s, &item);
            say(s, why.into());
        }
        Intent::ReportProblem => crate::frames::settings::go(s, "DW-0782"),
        Intent::FreeUpSpace => free_up_space(s, item),
        Intent::KeepOffline => keep_offline(s, item),
        Intent::OpenInDrive(path) => open_in_drive(s, tx, &path),
        Intent::OpenInBrowser(address) => open_in_browser(s, &address),
        Intent::NewMenu => new_menu(s),
        _ => return false,
    }
    true
}

thread_local! {
    /// The file a list last handed to another app, until its start answered: an answer that comes later names no file.
    /// With it, the app its kind opens with and whether that app was running then (dm-83). The window's thread only.
    static HANDED_OUT: std::cell::RefCell<Option<(DriveItem, Option<HandedTo>)>> = const { std::cell::RefCell::new(None) };
}

/// Dm-83: the app a file was handed to, as it was at the hand-over.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HandedTo {
    /// Where the app is (Launch Services' answer for the kind); asked again when the answer comes.
    path: String,
    /// Its name, as the page says it.
    name: String,
    /// It was running at the hand-over.
    running: bool,
}

/// `item` was handed to another app from a list: a start that fails later is this file's ([`open_failed_later`]).
pub fn handed_out(item: &DriveItem) {
    let to = apps::default_of(&item.name).map(|(path, name)| HandedTo {
        running: apps::running(&path),
        path,
        name,
    });
    HANDED_OUT.with(|held| *held.borrow_mut() = Some((item.clone(), to)));
}

/// The start of the file last handed out worked: a failure that comes later is not its.
pub fn handed_over() {
    HANDED_OUT.with(|held| held.borrow_mut().take());
}

/// The Mac's apps as the failed-open route asks them (dm-83): the default app of a file's kind, and whether an app
/// runs. A test's are its own ([`apps::fake`]); every other system has none.
mod apps {
    /// `(path, name)` of the app the Mac opens files named `name` with.
    pub(super) fn default_of(name: &str) -> Option<(String, String)> {
        let ext = name
            .rsplit_once('.')
            .map(|(_, ext)| ext)
            .filter(|ext| !ext.is_empty())?;
        #[cfg(test)]
        {
            FAKE.with(|apps| {
                apps.borrow()
                    .iter()
                    .find(|app| app.0 == ext)
                    .map(|app| (app.1.clone(), app.2.clone()))
            })
        }
        #[cfg(all(target_os = "macos", not(test)))]
        {
            crate::engine_host::open_with_apps::mac::default_app(ext)
        }
        #[cfg(not(any(test, target_os = "macos")))]
        {
            let _ = ext;
            None
        }
    }

    /// Whether the app at `path` runs now.
    pub(super) fn running(path: &str) -> bool {
        #[cfg(test)]
        {
            FAKE.with(|apps| apps.borrow().iter().any(|app| app.1 == path && app.3))
        }
        #[cfg(all(target_os = "macos", not(test)))]
        {
            use objc2_app_kit::NSRunningApplication;
            use objc2_foundation::{NSBundle, NSString, NSURL};
            let url = NSURL::fileURLWithPath(&NSString::from_str(path));
            NSBundle::bundleWithURL(&url)
                .and_then(|bundle| bundle.bundleIdentifier())
                .is_some_and(|id| NSRunningApplication::runningApplicationsWithBundleIdentifier(&id).count() > 0)
        }
        #[cfg(not(any(test, target_os = "macos")))]
        {
            let _ = path;
            false
        }
    }

    #[cfg(test)]
    thread_local! {
        /// The test's apps: `(extension, path, name, running)`.
        pub(super) static FAKE: std::cell::RefCell<Vec<(String, String, String, bool)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// The test's apps, for the window's thread.
    #[cfg(test)]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only macOS calls it
    pub(super) fn fake(apps: &[(&str, &str, &str, bool)]) {
        FAKE.with(|held| {
            *held.borrow_mut() = apps
                .iter()
                .map(|(ext, path, name, running)| (ext.to_string(), path.to_string(), name.to_string(), *running))
                .collect()
        });
    }
}

/// The failed-open route: `item` did not open (no app took it, the system refused, its copy is not there). The
/// viewer shows the file's page with the reason on it and the other ways out (Open with, Show in Finder), and the
/// reason is logged (its kind, never a name). `false`: there is no page to show it on (a folder, no session, a
/// window with no viewer); the caller says it its own way.
pub fn open_failed(s: &mut State, item: &DriveItem, why: ActionError) -> bool {
    if item.is_folder || !viewers::open_item(s, item) {
        return false;
    }
    let Some(ui) = viewers::ui(s).filter(|ui| ui.file.id == item.id) else {
        return false;
    };
    tracing::warn!("open: a file did not open ({})", why_words(why));
    // A file the viewer shows after all, or one that says why it stopped, keeps what it shows.
    if let Body::NotPreviewable(shown) = ui.file.body {
        if UnsupportedReason::of(shown).is_none() {
            unsupported::open_unsupported(&mut ui.file, UnsupportedReason::UnknownType);
        }
        unsupported::set_note(&item.id, Some(Note::Failed(Toast::failure(Action::Open, why))));
    }
    true
}

/// [`open_failed`] for a start that answered later: the file is the one last handed out. `false`: none was, or it
/// has no page, or an open editor holds unsaved changes; the caller says it its own way.
///
/// Dm-83, RC14: the .eps started Adobe Illustrator (it was in the Dock) and its page said "Couldn't open.": the
/// system's answer came as a failure while the app was still starting with the file. On a Mac, when the app its kind
/// opens with was not running at the hand-over and runs now, the open started it with the file: that is no failure.
/// Its page, where it is open, says "Opened in <app>", and the log says what the system answered.
pub fn open_failed_later(s: &mut State, why: ActionError) -> bool {
    match HANDED_OUT.with(|held| held.borrow_mut().take()) {
        Some((item, Some(to))) if cfg!(target_os = "macos") && !to.running && apps::running(&to.path) => {
            tracing::info!(
                "open: the system answered that a file did not open ({}), but its app was started with it; it is shown as opened",
                why_words(why)
            );
            unsupported::set_note(&item.id, Some(Note::Opened(to.name)));
            true
        }
        // Its page would take the place of an editor with unsaved changes: the caller's message says it instead.
        Some(_) if viewers::unsaved_guard::holds(s) => false,
        Some((item, _)) => open_failed(s, &item, why),
        None => false,
    }
}

/// The kind of a failed open, for the log (never a name).
// words for the log
fn why_words(why: ActionError) -> &'static str {
    match why {
        ActionError::Unavailable => "sync is not running",
        ActionError::Offline => "offline",
        ActionError::NoRoom => "no space",
        ActionError::NotOnThisSystem => "not on this system",
        _ => "the system did not open it",
    }
}

/// What a command says when the running editor did not take it.
pub const NOT_TAKEN: &str = "That change was not taken. Try again.";

/// A command the office editor's controls sent here because its source did not take it. With an editor running on
/// the open document that is a refusal, said as one; a stopped editor says that it stopped. `false`: no editor runs
/// (the board's sample document): the router's "Not built yet".
fn office_command(s: &mut State) -> bool {
    let Some(ui) = viewers::ui(s) else { return false };
    let Some(edit) = ui.office.edit.as_ref() else {
        return false;
    };
    let words = if edit.stopped {
        crate::frames::office::edit::recovery::read_only_words()
    } else {
        NOT_TAKEN
    };
    ui.toast = Some(words.to_string());
    true
}

/// The viewer's own toast.
fn say(s: &mut State, words: String) {
    if let Some(ui) = viewers::ui(s) {
        ui.toast = Some(words);
    }
}

/// The open file as Files knows it: its row when the folder shown holds it, else what the viewer knows of it.
fn open_item(s: &mut State) -> Option<DriveItem> {
    let ui = viewers::ui(s)?;
    let (id, name, offline) = (ui.file.id.clone(), ui.file.name.clone(), ui.file.details.offline);
    if let Some(row) = s.listing.items.iter().find(|row| row.id == id) {
        return Some(row.clone());
    }
    let pc_status = offline.then(|| {
        if crate::source_engine::kept_is_here(&id) {
            "available_offline".to_string()
        } else {
            "keeping".to_string()
        }
    });
    Some(DriveItem {
        id,
        parent_id: s.listing.folder.id.clone(),
        name,
        is_folder: false,
        size: None,
        child_count: None,
        modified_at: String::new(),
        mime: None,
        has_thumbnail: false,
        shared_type: None,
        shared_badges: Vec::new(),
        pc_status,
        is_protected: false,
    })
}

fn row_of(s: &State, item: &DriveItem) -> Option<usize> {
    s.listing.items.iter().position(|row| row.id == item.id)
}

fn share(s: &mut State, item: DriveItem) {
    if !s.begin_share_for(vec![item]) {
        say(s, "This file is protected and can't be shared".into());
    }
}

fn trash(s: &mut State, tx: &mut Tx, item: DriveItem) {
    let before = s.actions.toast;
    // In the folder shown: Files' own path, with its Undo toast and its answer from a source that answers later.
    let moved = if let Some(row) = row_of(s, &item) {
        s.select_only(row);
        s.trash_selection(tx);
        match s.actions.toast {
            Some(Toast::Failed(action, why)) if before != s.actions.toast => Err((action, why)),
            _ => Ok(()),
        }
    } else {
        // A file Files' list does not show: ask the source, and hold it for Undo.
        match s.actions.source.trash(std::slice::from_ref(&item)) {
            // Accepted, not done: said with its Undo once it is (`State::trash_answered`). The empty id is no folder and
            // never the one shown (the top level is `None`), so Undo puts no row in a list the file is not in.
            Ok(()) if s.actions.source.answers_later() => {
                s.actions.trash.moving.push(crate::frames::files::to_trash::Moving {
                    place: 0,
                    item,
                    folder: Some(String::new()),
                });
                Ok(())
            }
            Ok(()) => {
                s.actions.undo = vec![(0, item)];
                s.actions.toast = Some(Toast::Trashed);
                s.actions.toast_until = Some(std::time::Instant::now() + Toast::Trashed.stays());
                tx.wake_after(Toast::Trashed.stays());
                Ok(())
            }
            Err(why) => Err((Action::Trash, why)),
        }
    };
    match moved {
        Ok(()) => viewers::close(s),
        // The file stays open and says why in its own toast.
        Err((action, why)) => {
            s.actions.toast = before;
            say(s, Toast::failure(action, why));
        }
    }
}

/// Rename: Files' own, on the open file's row. The viewer closes and the row's name becomes a field. A file the
/// folder shown does not hold has no row to rename: the viewer says so.
fn rename(s: &mut State, tx: &mut Tx, item: DriveItem) {
    let Some(row) = row_of(s, &item) else {
        return say(s, "Open its folder in Files to rename it".into());
    };
    s.select_only(row);
    viewers::close(s);
    s.begin_rename(tx);
}

/// Why the open file is not edited here. What the folder shown says counts only for a file it lists: an open file of
/// another place (from Search) is not judged by it.
pub(crate) fn why_not_edit(s: &State, item: &DriveItem) -> &'static str {
    if s.protects(std::slice::from_ref(item)) {
        return "This file is in a protected backup and can't be edited";
    }
    let listed = s.listing.items.iter().any(|row| row.id == item.id);
    if listed && s.in_read_only_share() {
        return "You can only look at this file. Its owner can let you edit it.";
    }
    if cfg!(target_os = "macos") && listed && s.in_a_share() {
        return "Files others share can't be edited on a Mac yet. Open it on the web to edit it.";
    }
    match s.viewer.ui.as_ref().map(|ui| ui.origin()) {
        Some(Origin::Beebeeb | Origin::BeebeebNotThisPcs | Origin::BeebeebUnconfirmedHere) => {
            concat!(
                "Not on ",
                beebeeb_engine::device_word!(),
                ": keep it available offline to edit it here"
            )
        }
        _ => "This file is read-only here",
    }
}

fn free_up_space(s: &mut State, item: DriveItem) {
    let words = match s.actions.source.free_up_space(std::slice::from_ref(&item)) {
        Ok(()) => "Freed up space: this file stays in Beebeeb".to_string(),
        Err(why) => Toast::failure(Action::FreeUpSpace, why),
    };
    say(s, words);
}

fn keep_offline(s: &mut State, item: DriveItem) {
    let words = match s.actions.source.keep_offline(std::slice::from_ref(&item), true) {
        Ok(()) => "Making this file available offline".to_string(),
        Err(why) => Toast::failure(Action::KeepOffline, why),
    };
    say(s, words);
}

/// A file in Drive to open: a name from "Files" (the office editor's command search), or a link as a note wrote it.
/// A name is one of the folder shown, taken as it is (whatever characters it has); a link resolves in the folder the
/// open file is in (a name, `./name`, or the full path from Files), and anything that is not in Drive (a drive
/// letter, `..`, a scheme, backslashes) is refused. Changes no version holds are asked about first, as Back asks:
/// the open file stays until that is answered.
fn open_in_drive(s: &mut State, tx: &mut Tx, path: &str) {
    let Some(ui) = viewers::ui(s) else { return };
    if ui.hold_for_changes() {
        return;
    }
    let here: Vec<String> = ui.file.path.clone();
    let named = s.listing.items.iter().find(|row| row.name == path).cloned();
    let row = match named {
        Some(row) => row,
        None => {
            let Some(name) = resolve_in_folder(path, &here) else {
                return say(s, "That link isn't in your Beebeeb Drive".into());
            };
            let Some(row) = s.listing.items.iter().find(|row| row.name == name).cloned() else {
                return say(s, "Couldn't find that in this folder".into());
            };
            row
        }
    };
    if row.is_folder {
        viewers::close(s);
        s.open_folder(Some(row.id));
    } else if !viewers::open_item(s, &row) {
        // Not a file this group shows: Files' own Open.
        viewers::close(s);
        if let Some(at) = row_of(s, &row) {
            s.select_only(at);
            s.open_selection(tx);
        }
    }
}

/// The name a note's `path` points at inside the folder `here` ("Files" and its folders, outermost first), or `None`
/// when it is not a path in Drive or not in that folder.
fn resolve_in_folder(path: &str, here: &[String]) -> Option<String> {
    let path = path.trim();
    if path.is_empty() || path.contains('\\') || path.contains(':') || path.contains('\0') {
        return None;
    }
    let (rooted, parts): (bool, Vec<&str>) = (
        path.starts_with('/'),
        path.split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect(),
    );
    if parts.contains(&"..") {
        return None;
    }
    let (name, folders) = parts.split_last()?;
    if folders.is_empty() && !rooted {
        return Some((*name).to_string());
    }
    // A path from the top: its folders are the open file's own.
    (folders == here.iter().map(String::as_str).collect::<Vec<_>>().as_slice()
        || folders == here.iter().skip(1).map(String::as_str).collect::<Vec<_>>().as_slice())
    .then(|| (*name).to_string())
}

/// The browser opens http(s) only; the window's page opener refuses everything it does not know.
fn open_in_browser(s: &mut State, address: &str) {
    let lower = address.trim().to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return say(s, "Only web links open in the browser".into());
    }
    if crate::engine_host::signin::open_web_page(address.trim()).is_err() {
        say(s, "Couldn't open that link".into());
    }
}

/// New's menu is Files': the viewer goes back to Files and the menu opens there (DW-0414).
fn new_menu(s: &mut State) {
    viewers::close(s);
    // A file that holds changes stays open (its own question); nothing opens behind it.
    if viewers::ui(s).is_none() && s.can_add() {
        s.toggle_menu(MenuKind::New);
    }
}
