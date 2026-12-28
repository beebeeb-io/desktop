//! What others share with this person, in Finder: the folder "Shared with me", which rows are in it, what may be done with
//! them, and the words when something may not. Step 1: look and open.
//!
//! Must not: ask the server, change a row, or decide anything for the app's own window.
//! Tests: ipc_socket/tests/shared_items.rs

use super::*;
use crate::state_db::fp_shared::{FP_SHARED_WITH_ME, FpShared};
use crate::state_db::{
    FileChange, FileContractState, FileEntry, FileStatus, FpChangeKind, Namespace, PlaceOfNew, StateDb,
};

/// Only Finder has the folder; elsewhere every answer here is the one for an item nobody shares.
pub(super) const IN_FINDER: bool = cfg!(any(target_os = "macos", test, feature = "test-support"));

pub(super) const LOOK_ONLY: &str =
    "What others share with you can only be looked at in Finder for now. Open it on the web to change it.";
pub(super) const THIS_FOLDER: &str = "Beebeeb makes this folder for what others share with you. It can't be changed.";
pub(super) const WAS_SHARED: &str =
    "What was in this folder is no longer shared with you. Your copy stays on this Mac.";
pub(super) const NOT_YET: &str = "This file isn't shared with you yet. Ask its owner to open Beebeeb and share it.";
pub(super) const NO_LONGER: &str = "This file is no longer shared with you.";
pub(super) const NOT_NOW: &str = "Beebeeb couldn't open this file now. Try again.";
/// What the extension says when no app answers it.
pub(super) const UNLOCK: &str = "Open Beebeeb and unlock your vault.";

/// What one listing, one page of the change feed or one answer reads once.
#[derive(Debug, Clone, Copy)]
pub(super) struct SharedView {
    shown: bool,
    /// A listing knows for all its rows whether the folder they are in is somebody else's.
    in_a_share: Option<bool>,
}

impl SharedView {
    /// For one item, which is given whatever could be read.
    pub(super) fn read(db: &StateDb) -> Self {
        Self::try_read(db).unwrap_or(Self {
            shown: false,
            in_a_share: None,
        })
    }

    /// For a listing or the change feed: a read that failed is never "the folder is gone", which Finder would act on.
    pub(super) fn try_read(db: &StateDb) -> rusqlite::Result<Self> {
        Ok(Self {
            shown: IN_FINDER && db.fp_shared()? == FpShared::Shown,
            in_a_share: None,
        })
    }

    pub(super) fn of_folder(db: &StateDb, container_id: &str) -> rusqlite::Result<Self> {
        let view = Self::try_read(db)?;
        Ok(Self {
            in_a_share: Some(view.shown && is_in_a_share(db, container_id)?),
            ..view
        })
    }

    pub(super) fn shown(self) -> bool {
        self.shown
    }
}

/// Whether the folder `parent_id` is somebody else's: "Shared with me" itself, a shared folder, one in it, or one that was
/// shared until a moment ago. An error is not a no.
pub(super) fn is_in_a_share(db: &StateDb, parent_id: &str) -> rusqlite::Result<bool> {
    if !IN_FINDER {
        return Ok(false);
    }
    if parent_id == FP_SHARED_WITH_ME {
        return Ok(true);
    }
    // The system can still name a new folder by the id it had before its create landed.
    let landed = db.resolve_alias(parent_id)?;
    let folder = landed.as_deref().unwrap_or(parent_id);
    Ok(matches!(db.place_of_new(Some(folder))?, PlaceOfNew::Share(_)) || db.fp_was_shared(folder)?)
}

/// Whether the item is somebody else's, or new in a folder of theirs: that one reads as an own row until the owner's list
/// names it.
fn is_theirs(db: &StateDb, view: SharedView, contract: &FileContractState) -> rusqlite::Result<bool> {
    if !IN_FINDER || contract.namespace == Namespace::SharedWithMe {
        return Ok(IN_FINDER);
    }
    let Some(folder) = contract.parent_id.as_deref().filter(|_| view.shown) else {
        return Ok(false);
    };
    match view.in_a_share {
        Some(known) => Ok(known),
        None => is_in_a_share(db, folder),
    }
}

/// [`is_theirs`] for an item that is shown, whatever could be read. A change of it asks again.
fn is_somebody_elses(db: &StateDb, view: SharedView, contract: &FileContractState) -> bool {
    is_theirs(db, view, contract).unwrap_or(contract.namespace == Namespace::SharedWithMe)
}

/// A shared row Finder gets no item for: the folder is not there, or the item is on its way to its owner's Trash.
pub(super) fn not_in_finder(view: SharedView, entry: &FileEntry, contract: &FileContractState) -> bool {
    IN_FINDER
        && contract.namespace == Namespace::SharedWithMe
        && (!view.shown || entry.status == FileStatus::Trashing)
}

/// The name an item has in Finder: its own, but for one of the person's own at the top that is called like the folder.
pub(super) fn shown_name(view: SharedView, entry: &FileEntry, contract: &FileContractState) -> String {
    let name = super::payloads::filename_from_path(&entry.path);
    let namesake = view.shown
        && contract.namespace == Namespace::MyFiles
        && contract.parent_id.is_none()
        && entry.status != FileStatus::Trashing
        && crate::shared_container::is_container(&entry.path);
    if namesake {
        crate::shared_container::beside_as(&name, &entry.file_id, entry.is_dir())
    } else {
        name
    }
}

/// Whether `name` is the folder's name with an item's mark after it, as Finder shows an own item of that name.
pub(super) fn is_marked_container(name: &str) -> bool {
    let container = crate::shared_container::NAME;
    name.get(..container.len()).is_some_and(|start| start.eq_ignore_ascii_case(container))
        && name[container.len()..]
            .strip_prefix(" (")
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|mark| mark.len() == 4 && mark.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

/// An own item at the top that is called like the folder, asked for by the name Finder had for it while that folder was
/// there ("Shared with me (3f2a)"): the system names it so again after a sign-in. The answer has the name that was
/// asked for, as the extension takes no other; a line in the change log brings the name it has now.
pub(super) fn by_its_marked_name(
    db: &StateDb,
    filename: &str,
    kind: &str,
) -> rusqlite::Result<Option<FileProviderItemPayload>> {
    if !IN_FINDER || !is_marked_container(filename) {
        return Ok(None);
    }
    for (entry, _pinned) in db.children_of(None)? {
        if entry.status == FileStatus::Trashing || !crate::shared_container::is_container(&entry.path) {
            continue;
        }
        let own = contract_of(db, &entry.file_id)?
            .is_some_and(|contract| contract.namespace == Namespace::MyFiles && contract.parent_id.is_none());
        let name = super::payloads::filename_from_path(&entry.path);
        if !own || crate::shared_container::beside_as(&name, &entry.file_id, entry.is_dir()) != filename {
            continue;
        }
        let mut payload = file_entry_payload_for_db(db, &entry, FP_ROOT_APPLE);
        if payload.kind != kind {
            continue;
        }
        if payload.filename != filename {
            payload.filename = filename.to_string();
            if let Some(version) = payload.metadata_version.as_mut() {
                version.push_str(":beside");
            }
            #[cfg(any(target_os = "macos", test, feature = "test-support"))]
            db.record_file_change(&entry.file_id, FpChangeKind::Modified, None)?;
        }
        return Ok(Some(payload));
    }
    Ok(None)
}

fn refuse_all(payload: &mut FileProviderItemPayload, words: &str) {
    payload.protected = true;
    payload.protected_reason = Some(words.to_string());
    payload.protected_rename_reason = Some(words.to_string());
    payload.protected_move_reason = Some(words.to_string());
    payload.protected_write_reason = Some(words.to_string());
}

/// The last word on an item: what the rows and rights before it say of a shared one is for the app's window.
pub(super) fn present(
    db: &StateDb,
    view: SharedView,
    entry: &FileEntry,
    contract: &FileContractState,
    payload: &mut FileProviderItemPayload,
) {
    let suffix = if is_somebody_elses(db, view, contract) {
        payload.from_a_share = true;
        if contract.local_base_version == contract.current_version {
            payload.known_sha256.clone_from(&contract.local_hash);
        }
        payload.added_by_someone_else = false;
        payload.capabilities = CAP_READ;
        refuse_all(payload, LOOK_ONLY);
        ":shared-ro"
    } else {
        let name = shown_name(view, entry, contract);
        if name == payload.filename {
            return;
        }
        payload.filename = name;
        ":beside"
    };
    if let Some(version) = payload.metadata_version.as_mut() {
        version.push_str(suffix);
    }
}

/// The folder. It has no date: Finder shows none.
pub(super) fn container_payload(db: &StateDb) -> FileProviderItemPayload {
    let mut folder = FileProviderItemPayload {
        identifier: FP_SHARED_WITH_ME.to_string(),
        parent_identifier: FP_ROOT_APPLE.to_string(),
        filename: crate::shared_container::NAME.to_string(),
        kind: "folder".to_string(),
        size_bytes: 0,
        content_type: None,
        status: "local".to_string(),
        capabilities: CAP_READ,
        version_identifier: Some("shared:1".to_string()),
        created_at: None,
        modified_at: None,
        child_item_count: Some(db.fp_shared_top_count().unwrap_or(0)),
        content_version: Some("shared:1".to_string()),
        metadata_version: Some("shared:1".to_string()),
        pinned: false,
        added_by_someone_else: false,
        send_trouble: None,
        from_a_share: false,
        known_sha256: None,
        protected: false,
        protected_reason: None,
        protected_rename_reason: None,
        protected_move_reason: None,
        protected_write_reason: None,
        read_only_badge: false,
    };
    refuse_all(&mut folder, THIS_FOLDER);
    folder
}

/// What the change feed says of a line about the folder or a shared item: its kind and its item. `None`: the listing's own
/// rules hold (an own item, or one without a row). An error: a read failed, so the line is asked for again.
pub(super) fn feed_change(
    db: &StateDb,
    view: SharedView,
    change: &FileChange,
) -> rusqlite::Result<Option<(&'static str, Option<FileProviderItemPayload>)>> {
    let deleted = FpChangeKind::Deleted.as_str();
    let kind = change.kind.as_str();
    // Gone and back before Finder asked: one page would say both, and the delete is done last. What is there now counts.
    let there = if kind == deleted {
        FpChangeKind::Modified.as_str()
    } else {
        kind
    };
    if change.file_id == FP_SHARED_WITH_ME {
        return Ok(Some(if view.shown {
            (there, Some(container_payload(db)))
        } else {
            (deleted, None)
        }));
    }
    let Some(entry) = read_now(db.get_file(&change.file_id))? else {
        return Ok(None);
    };
    let Some(contract) = read_now(db.get_file_contract_state(&change.file_id))? else {
        return Ok(None);
    };
    if contract.namespace != Namespace::SharedWithMe {
        return Ok(None);
    }
    Ok(Some(if !super::payloads::has_file_name(&entry.path) {
        (deleted, None)
    } else if !view.shown {
        // Without the folder, and where there is no Finder: a line without an item, which the extension skips; a delete is
        // a delete.
        (kind, None)
    } else if not_in_finder(view, &entry, &contract) {
        (deleted, None)
    } else {
        (there, Some(file_entry_payload_for_db(db, &entry, FP_ROOT_APPLE)))
    }))
}

pub(super) fn refused(op: &'static str, words: &str) -> IpcResponse {
    tracing::warn!(op, reason = "shared_look_only", "Finder write refused");
    IpcResponse::Error {
        message: words.to_string(),
    }
}

/// The answer that ends a write here, if one does. A read that failed says nothing of whose item it is: the system hands
/// the change over again.
pub(super) fn ends_write(
    op: &'static str,
    refusal: rusqlite::Result<Option<&'static str>>,
) -> Option<IpcResponse> {
    match refusal {
        Ok(words) => words.map(|words| refused(op, words)),
        Err(_) => Some(unread(op)),
    }
}

pub(super) fn unread(op: &'static str) -> IpcResponse {
    log_refused_write(op, "database");
    write_unanswered()
}

/// The contract of the item a request names. A provisional id whose create landed names the item it became.
fn contract_of(db: &StateDb, file_id: &str) -> rusqlite::Result<Option<FileContractState>> {
    let contract = read_now(db.get_file_contract_state(file_id))?;
    if contract.is_some() {
        return Ok(contract);
    }
    match db.resolve_alias(file_id)? {
        Some(landed) => read_now(db.get_file_contract_state(&landed)),
        None => Ok(None),
    }
}

/// `StateDb::fp_was_shared`, also by the provisional id the item had.
fn was_shared(db: &StateDb, file_id: &str) -> rusqlite::Result<bool> {
    let landed = db.resolve_alias(file_id)?;
    Ok(IN_FINDER && db.fp_was_shared(landed.as_deref().unwrap_or(file_id))?)
}

/// Why nothing is made in `parent_id`, the folder as the system named it.
pub(super) fn refuses_new(db: &StateDb, parent_id: Option<&str>) -> rusqlite::Result<Option<&'static str>> {
    let Some(folder) = parent_id.filter(|_| IN_FINDER) else {
        return Ok(None);
    };
    if folder == FP_SHARED_WITH_ME {
        return Ok(Some(THIS_FOLDER));
    }
    if was_shared(db, folder)? {
        return Ok(Some(WAS_SHARED));
    }
    Ok(is_in_a_share(db, folder)?.then_some(LOOK_ONLY))
}

/// Why an item the system could not delete, because it was changed, is not made again: it was somebody else's, wherever
/// it is made now. `template` is the item the delete was for.
pub(super) fn refuses_template(db: &StateDb, template: Option<&str>) -> rusqlite::Result<Option<&'static str>> {
    let Some(template) = template.filter(|_| IN_FINDER) else {
        return Ok(None);
    };
    if template == FP_SHARED_WITH_ME || was_shared(db, template)? {
        return Ok(Some(WAS_SHARED));
    }
    match contract_of(db, template)? {
        Some(contract) => Ok(is_theirs(db, SharedView::try_read(db)?, &contract)?.then_some(LOOK_ONLY)),
        None => Ok(None),
    }
}

/// A replayed create that found no item: nothing is made in a share, what was the folder "Shared with me" does not
/// become a folder of the person's own with somebody else's files in it, and before the first list is in nobody knows
/// what is not there: the system asks again.
pub(super) fn refuses_replay(
    db: &StateDb,
    container_id: &str,
    filename: &str,
    kind: &str,
) -> rusqlite::Result<Option<&'static str>> {
    let refused = if !is_file_provider_root(container_id) {
        refuses_new(db, Some(container_id))?
    } else if IN_FINDER
        && kind == "folder"
        && crate::shared_container::is_container(filename)
        && db.fp_shared()? == FpShared::Gone
    {
        Some(WAS_SHARED)
    } else {
        None
    };
    if refused.is_some() {
        return Ok(refused);
    }
    if IN_FINDER && db.get_sync_cursor()?.is_none() {
        return Ok(Some(super::server::ENGINE_BUSY));
    }
    Ok(None)
}

pub(super) fn refuses_delete(db: &StateDb, file_id: &str) -> rusqlite::Result<Option<&'static str>> {
    if !IN_FINDER {
        return Ok(None);
    }
    let view = SharedView::try_read(db)?;
    if file_id == FP_SHARED_WITH_ME {
        // Not there any more: a delete of it is done, as for any item that is gone.
        return Ok(view.shown().then_some(THIS_FOLDER));
    }
    match contract_of(db, file_id)? {
        Some(contract) => Ok(is_theirs(db, view, &contract)?.then_some(LOOK_ONLY)),
        None => Ok(None),
    }
}

/// The whole answer to a change of the folder or of a shared item. `None`: go on. A tag or the date it was last opened
/// changes nothing here and goes on: the answer then names the item as it is, unless Finder is given no item for it.
pub(super) fn answer_modify(
    db: &StateDb,
    file_id: &str,
    contents: bool,
    name_changed: Option<bool>,
    parent_changed: Option<bool>,
) -> rusqlite::Result<Option<IpcResponse>> {
    if !IN_FINDER {
        return Ok(None);
    }
    if file_id == FP_SHARED_WITH_ME {
        // Always with the item: an answer without one takes the folder off the disk.
        return Ok(Some(IpcResponse::WriteQueued {
            item: Some(container_payload(db)),
            ignored: false,
            message: "unchanged".into(),
        }));
    }
    let view = SharedView::try_read(db)?;
    let Some(contract) = contract_of(db, file_id)? else {
        return Ok(None);
    };
    if !is_theirs(db, view, &contract)? {
        return Ok(None);
    }
    let changes = contents || name_changed != Some(false) || parent_changed != Some(false);
    let on_its_way_out =
        read_now(db.get_file(&contract.file_id))?.is_some_and(|entry| not_in_finder(view, &entry, &contract));
    Ok((changes || on_its_way_out).then(|| refused("modify", LOOK_ONLY)))
}

/// What a person reads when a shared file did not open: never the text of the error, which can name the share. `category` is
/// `open_failure`'s. `None`: one of their own.
pub(super) fn open_words(db: &StateDb, file_id: &str, category: &str) -> Option<&'static str> {
    let words = match category {
        "not_found" | "forbidden" | "share_ended" => NO_LONGER,
        "other" => NOT_YET,
        "locked" => UNLOCK,
        _ => NOT_NOW,
    };
    let of_a_share = || -> rusqlite::Result<Option<&'static str>> {
        if !IN_FINDER {
            return Ok(None);
        }
        Ok(match contract_of(db, file_id)? {
            Some(contract) if contract.namespace != Namespace::SharedWithMe => None,
            // Beebeeb answers as for a file that is gone while the share waits for its key.
            Some(contract)
                if matches!(category, "not_found" | "forbidden")
                    && read_now(db.get_file(&contract.file_id))?.is_some_and(|row| {
                        crate::engine_bridge::is_opening_name(&super::payloads::filename_from_path(&row.path))
                    }) =>
            {
                Some(NOT_YET)
            }
            Some(_) => Some(words),
            None => was_shared(db, file_id)?.then_some(NO_LONGER),
        })
    };
    // Whose it is could not be read: words that fit any file.
    of_a_share().unwrap_or(Some(NOT_NOW))
}
