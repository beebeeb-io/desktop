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
            in_a_share: Some(view.shown && read_in_a_share(db, container_id)?),
            ..view
        })
    }

    pub(super) fn shown(self) -> bool {
        self.shown
    }
}

/// Whether the folder `parent_id` is somebody else's: "Shared with me" itself, a shared folder, one in it, or one that was
/// shared until a moment ago.
pub(super) fn is_in_a_share(db: &StateDb, parent_id: &str) -> bool {
    read_in_a_share(db, parent_id).unwrap_or(false)
}

/// [`is_in_a_share`], and whether its reads worked.
fn read_in_a_share(db: &StateDb, parent_id: &str) -> rusqlite::Result<bool> {
    Ok(IN_FINDER
        && (parent_id == FP_SHARED_WITH_ME
            || matches!(db.place_of_new(Some(parent_id))?, PlaceOfNew::Share(_))
            || db.fp_was_shared(parent_id)?))
}

/// Whether the item is somebody else's, or new in a folder of theirs: that one reads as an own row until the owner's list
/// names it.
pub(super) fn is_somebody_elses(db: &StateDb, view: SharedView, contract: &FileContractState) -> bool {
    IN_FINDER
        && (contract.namespace == Namespace::SharedWithMe
            || (view.shown
                && contract
                    .parent_id
                    .as_deref()
                    .is_some_and(|folder| view.in_a_share.unwrap_or_else(|| is_in_a_share(db, folder)))))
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
        from_a_share: false,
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
    let Some(entry) = super::listing::read_now(db.get_file(&change.file_id))? else {
        return Ok(None);
    };
    let Some(contract) = super::listing::read_now(db.get_file_contract_state(&change.file_id))? else {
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
    log_refused_write(op, "shared_look_only");
    IpcResponse::Error {
        message: words.to_string(),
    }
}

/// Why nothing is made in `parent_id`, the folder as the system named it.
pub(super) fn refuses_new(db: &StateDb, parent_id: Option<&str>) -> Option<&'static str> {
    let folder = parent_id?;
    if IN_FINDER && folder == FP_SHARED_WITH_ME {
        return Some(THIS_FOLDER);
    }
    if IN_FINDER && db.fp_was_shared(folder).unwrap_or(false) {
        return Some(WAS_SHARED);
    }
    is_in_a_share(db, folder).then_some(LOOK_ONLY)
}

/// A replayed create that found no item: nothing is made in a share, and what was the folder "Shared with me" does not
/// become a folder of the person's own with somebody else's files in it.
pub(super) fn refuses_replay(db: &StateDb, container_id: &str, filename: &str, kind: &str) -> Option<&'static str> {
    if is_file_provider_root(container_id) {
        let was_it = kind == "folder" && crate::shared_container::is_container(filename);
        return (IN_FINDER && was_it && matches!(db.fp_shared(), Ok(FpShared::Gone))).then_some(WAS_SHARED);
    }
    refuses_new(db, Some(container_id))
}

pub(super) fn refuses_delete(db: &StateDb, file_id: &str) -> Option<&'static str> {
    let view = SharedView::read(db);
    if file_id == FP_SHARED_WITH_ME {
        // Not there any more: a delete of it is done, as for any item that is gone.
        return view.shown().then_some(THIS_FOLDER);
    }
    let contract = db.get_file_contract_state(file_id).ok().flatten()?;
    is_somebody_elses(db, view, &contract).then_some(LOOK_ONLY)
}

/// The whole answer to a change of the folder or of a shared item. `None`: go on. A tag or the date it was last opened
/// changes nothing here and goes on: the answer then names the item as it is.
pub(super) fn answer_modify(
    db: &StateDb,
    file_id: &str,
    contents: bool,
    name_changed: Option<bool>,
    parent_changed: Option<bool>,
) -> Option<IpcResponse> {
    if IN_FINDER && file_id == FP_SHARED_WITH_ME {
        // Always with the item: an answer without one takes the folder off the disk.
        return Some(IpcResponse::WriteQueued {
            item: Some(container_payload(db)),
            ignored: false,
            message: "unchanged".into(),
        });
    }
    let contract = db.get_file_contract_state(file_id).ok().flatten()?;
    if !is_somebody_elses(db, SharedView::read(db), &contract) {
        return None;
    }
    (contents || name_changed != Some(false) || parent_changed != Some(false)).then(|| refused("modify", LOOK_ONLY))
}

/// What a person reads when a shared file did not open: never the text of the error, which can name the share. `category` is
/// `hydrate_failure_category`'s. `None`: one of their own.
pub(super) fn open_words(db: &StateDb, file_id: &str, category: &str) -> Option<&'static str> {
    let shared = db.get_file_contract_state(file_id).ok().flatten()?.namespace == Namespace::SharedWithMe;
    (IN_FINDER && shared).then_some(match category {
        "not_found" | "forbidden" => NO_LONGER,
        "other" => NOT_YET,
        _ => NOT_NOW,
    })
}
