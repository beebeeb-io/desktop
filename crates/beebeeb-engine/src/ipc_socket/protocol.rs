//! `protocol` items split out of `ipc_socket.rs`.

use super::*;

#[derive(Debug, Serialize, Deserialize)]
pub enum IpcRequest {
    GetFileStatus {
        file_id: String,
    },
    /// Task 1697: the replica enumerator's change feed. `since_anchor` is the
    /// opaque sync-anchor cursor from a previous `FileProviderChanges` reply
    /// (or absent at genesis). Paged: at most 100 changes per reply, with
    /// `next_anchor` doubling as the resume token while more remain.
    ListChanges {
        /// Opaque cursor bytes (decimal ASCII of the change-log rowid).
        /// Absent = enumerate from the beginning of retained history.
        #[serde(default)]
        since_anchor: Option<String>,
        /// Requested page size; clamped to `[1, 100]`.
        #[serde(default)]
        limit: Option<u32>,
        /// The extension asks for the working set, the changes Finder follows: how far it read is noted. Absent for a
        /// folder's own question and for an extension of an earlier version.
        #[serde(default)]
        working_set: bool,
    },
    /// Task 1697: the replica's `currentSyncAnchor` — served from the
    /// daemon's persistent cursor so it survives extension process death.
    /// With braces: the extension sends every request as `{"Name": {...}}`, and serde refuses that for a bare name.
    GetSyncAnchor {},
    /// Task 1697: publish the materialized container set (from the
    /// system's materialized-items callbacks) so the daemon can filter
    /// working-set signals to materialized parents.
    ReportMaterialized {
        container_ids: Vec<String>,
    },
    HydrateFile {
        file_id: String,
        dest_path: String,
        /// Opt in to `HydrateProgress` frames before the final reply (task
        /// 1670 issue 3). Absent/false for old extensions, which read exactly
        /// one reply and would mistake the first progress frame for it.
        #[serde(default)]
        progress: bool,
    },
    ListFileProviderItems {
        container_id: String,
        /// The last id of the part before (`FileProviderItems::next`); absent: from the start.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
        /// At most this many rows are read for this answer; absent: the whole folder in one answer, as an extension of an
        /// earlier version asks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// mac-258: the one child of `container_id` with this name and kind ("folder" | "file"), as
    /// `ListFileProviderItems` would list it, read through the parent index. The extension's
    /// `.mayAlreadyExist` check asks this instead of listing the whole parent (mac-255: a reimport
    /// replays thousands of creates, and each listed a folder of thousands of rows).
    FindFileProviderChild {
        container_id: String,
        filename: String,
        kind: String,
    },
    QueueFinderCreate {
        parent_id: Option<String>,
        filename: String,
        kind: String,
        contents_path: Option<String>,
        content_type: Option<String>,
        /// Idempotency key (task 1684), stable across the system's retries of
        /// the same logical `createItem`. Absent from an old extension, which
        /// then gets exactly the pre-1684 behaviour. See `crate::ipc_write_dedup`
        /// and docs/IPC_PROTOCOL.md.
        #[serde(default)]
        request_id: Option<String>,
        /// The system recreates an item it could not delete because the person edited it
        /// (`NSFileProviderCreateItemDeletionConflicted`, spec 2026-10-09 §7.2). Absent from
        /// an older extension, which then gets an ordinary create.
        #[serde(default)]
        deletion_conflicted: bool,
        /// With `deletion_conflicted`: the template's identifier, the item the delete was for.
        #[serde(default)]
        template_identifier: Option<String>,
        /// With `deletion_conflicted`: the template's content version, the base of the edit.
        #[serde(default)]
        template_content_version: Option<String>,
    },
    QueueFinderModify {
        file_id: String,
        parent_id: Option<String>,
        filename: String,
        kind: String,
        contents_path: Option<String>,
        content_type: Option<String>,
        base_version_identifier: Option<String>,
        /// Idempotency key (task 1684); see `QueueFinderCreate::request_id`.
        #[serde(default)]
        request_id: Option<String>,
        /// Whether the person changed the name (`filename` is sent either way). Absent from an older extension.
        #[serde(default)]
        name_changed: Option<bool>,
        /// Whether the person moved the item (`parent_id` is sent either way). Absent from an older extension.
        #[serde(default)]
        parent_changed: Option<bool>,
    },
    QueueFinderDelete {
        file_id: String,
        base_version_identifier: Option<String>,
        /// The item was in the Trash and is deleted for good, not moved to the Trash.
        /// Absent from an older extension: then it may still be put back.
        #[serde(default)]
        for_good: bool,
    },
    /// Task 1699: fetch the server's encrypted thumbnail variant for one
    /// file, decrypt it, and stage the plaintext at `dest_path` (bounded to
    /// the allowed roots, written `.part` + rename). The extension reads the
    /// staging file back and deletes it, mirroring the hydrate flow.
    FetchThumbnail {
        file_id: String,
        dest_path: String,
        /// Requested maximum pixel dimension; picks the server variant
        /// (`thumbnail_variant`, mirroring the Windows Cloud Files picker).
        max_dimension: u32,
    },
    GetSyncSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcResponse {
    FileStatus(FileProviderItemPayload),
    FileProviderItems {
        items: Vec<FileProviderItemPayload>,
        /// Given as `after` it brings the next part; absent: this was the last. A part can hold fewer items than its
        /// `limit`, or none, and still have a next.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<String>,
    },
    /// mac-258: the answer to `FindFileProviderChild`; `None` when the parent has no such child.
    FileProviderChild {
        item: Option<FileProviderItemPayload>,
    },
    /// Success with no payload. Deliberately an (empty) object on the wire —
    /// `{"Ok":{}}` — not the bare string `"Ok"` a unit variant serialises to:
    /// JSONSerialization on the Swift side rejects a top-level string unless
    /// fragments are allowed, which is what made every successful Finder
    /// hydrate surface as "daemon response was not valid JSON" (task 1670
    /// issue 3). The Swift reader still accepts the legacy bare string.
    Ok {},
    /// Sent only in answer to `HydrateFile { progress: true }`, zero or more
    /// times before the final reply. `total` is the plaintext size in bytes
    /// (0 when unknown); `done` is plaintext bytes decrypted so far.
    HydrateProgress {
        done: u64,
        total: u64,
    },
    Error {
        message: String,
    },
    WriteQueued {
        item: Option<FileProviderItemPayload>,
        ignored: bool,
        message: String,
    },
    /// A create or modify the app could not take NOW: nothing was staged or
    /// queued, and the person's file is unchanged on disk (spec
    /// 2026-10-09 §8.4: the app's staging folder cannot be created or
    /// written to). The extension reports it as a transient error
    /// (`uploadStagingFailed`, `serverUnreachable`), so the system keeps the
    /// change and retries the write; an `Error` would reach the system as
    /// `cannotSynchronize`, which it does not retry until the item changes
    /// again. `message` is a fixed reason, never a path.
    WriteRetryLater {
        message: String,
    },
    SyncSummary {
        syncing: u32,
        cloud_only: u32,
        conflicts: u32,
    },
    /// Task 1697: one page of the change log. `next_anchor` is present while
    /// more changes remain or after a delivered batch (the resume token /
    /// new anchor); `None` only when the log is empty.
    FileProviderChanges {
        changes: Vec<FileProviderChangePayload>,
        next_anchor: Option<String>,
    },
    /// Task 1697: `currentSyncAnchor` is served from the daemon's persistent
    /// cursor so it survives extension process death.
    FileProviderSyncAnchor {
        anchor: Option<String>,
    },
    /// Task 1699: `FetchThumbnail` succeeded; the decrypted thumbnail
    /// plaintext was staged atomically at the requested destination.
    /// `size_bytes` is the plaintext byte count (the extension reads the
    /// staging file back and deletes it).
    ThumbnailWritten {
        size_bytes: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileProviderItemPayload {
    pub identifier: String,
    pub parent_identifier: String,
    pub filename: String,
    pub kind: String,
    pub size_bytes: i64,
    // Absent when there is none, here and below: a large folder sends this for every item in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub status: String,
    pub capabilities: u32,
    pub version_identifier: Option<String>,
    /// Task 1697: server item creation time, seconds since the Unix epoch.
    /// `#[serde(default)]` keeps the payload readable by the 0.8.8 Swift
    /// decoder (absent -> no date).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    /// Task 1697: content modification time, seconds since the Unix epoch —
    /// what Finder renders as "Modified".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<i64>,
    /// Task 1697: real child count for folders (files: absent). The Swift
    /// `childItemCount` was hardcoded to 0 before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_item_count: Option<i64>,
    /// Task 1697: content-version component of `itemVersion` — the value whose
    /// change means "re-download + invalidate the thumbnail cache".
    #[serde(default)]
    pub content_version: Option<String>,
    /// Task 1697: metadata-version component — mtime/size/parent/name identity.
    /// Its change alone means "refresh metadata, keep the cached content".
    #[serde(default)]
    pub metadata_version: Option<String>,
    /// Task 1698: the row's effective pin state (own `pin_state`, else
    /// `inherited_pin_state`). Swift maps it to
    /// `.downloadEagerlyAndKeepDownloaded`; the root's `.downloadLazily`
    /// governs everything else. The cross-device pin backend is task 1683 —
    /// the pin set is this device's own today (deviation 1, task 1698).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// L12: this item's id is foreign-class, so it was added by someone else.
    /// Decided from the id class, never a server field. Older Swift decoders
    /// ignore it (`serde(default)` on the way back in).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub added_by_someone_else: bool,
    /// Why the file is not sent (`SendTrouble::word`); absent while nothing is wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_trouble: Option<String>,
    /// Somebody else's item, in a folder they shared: the extension marks a downloaded copy as from another person and
    /// never sends a replayed one.
    #[serde(default)]
    pub from_a_share: bool,
    /// Of a shared file this Mac fetched: the SHA-256 (lower-case hex) of the current version, by which the extension
    /// knows a replayed copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_sha256: Option<String>,
    /// LD-0113 §6.3: the Backups root, or this device's own backup of a folder it backs up now.
    /// Finder offers no delete, trash, rename or move for it (the daemon also drops those capability
    /// bits), and the extension refuses them as a second line. Older Swift decoders ignore it.
    #[serde(default)]
    pub protected: bool,
    /// The words the extension refuses a protected item's delete or trash with (core's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_reason: Option<String>,
    /// The words for a rename (the root's differ from its delete words).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_rename_reason: Option<String>,
    /// The words for a move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_move_reason: Option<String>,
    /// LD-0113 Amendment 7: the words for a content change (a protected item is read-only; the
    /// daemon also drops `CAP_WRITE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_write_reason: Option<String>,
    /// LD-0113 Amendment 8a: this is the Backups root, which Finder badges "Read-only" (core's
    /// `MSG_BADGE`, the decoration's label in the extension's Info.plist).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only_badge: bool,
}

/// One change-log row crossing the IPC bridge (task 1697).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileProviderChangePayload {
    pub file_id: String,
    /// created | modified | deleted | reparented | kept
    pub kind: String,
    #[serde(default)]
    pub old_parent_id: Option<String>,
    #[serde(default)]
    pub new_parent_id: Option<String>,
    /// The FULL item payload for created/modified/reparented rows (absent for
    /// deletions) so the replica's `didUpdateItems` needs no second
    /// round-trip. `#[serde(default)]` keeps the decoder tolerant.
    #[serde(default)]
    pub item: Option<FileProviderItemPayload>,
}

pub(super) const FP_ROOT: &str = "__fp_root__";

pub(super) const FP_ROOT_APPLE: &str = "NSFileProviderRootContainerItemIdentifier";

/// Task 1698: the SYSTEM trash container (macOS Trash / `supportsSyncingTrash`,
/// default YES — ruling `.claude/tasks/decisions/finder-trash-full-sync.md`).
/// Trashed items are presented as children of THIS container, outside the
/// single-root ruling (the trash view is system-managed, not a synthetic
/// folder under "Beebeeb").
pub const FP_TRASH_APPLE: &str = "NSFileProviderTrashContainerItemIdentifier";

/// The folder "Shared with me" (`shared_items.rs`).
pub(super) use crate::state_db::fp_shared::FP_SHARED_WITH_ME as NAMESPACE_SHARED_WITH_ME;

pub(super) const CAP_READ: u32 = 1 << 0;

pub const CAP_WRITE: u32 = 1 << 1;

pub(super) const CAP_RENAME: u32 = 1 << 2;

pub(super) const CAP_DELETE: u32 = 1 << 3;

/// `.allowsAddingSubItems` on the Swift side (task 1694). Bit 4, with the
/// SAME numbering on both sides of the XPC bridge — the payload crosses it
/// as a plain u32 (`FileProviderItemPayload.capabilities` ↔
/// `BeebeebProviderItem.capabilities`, Swift: `BeebeebProviderItem.addSubItems`).
pub(super) const CAP_ADD_SUBITEMS: u32 = 1 << 4;

/// `.allowsReparenting` on the Swift side (task 1697). Bit 5, same numbering
/// both sides of the bridge — Finder refuses a drag-MOVE out of an item
/// without it.
pub(super) const CAP_REPARENT: u32 = 1 << 5;

/// `.allowsTrashing` on the Swift side (task 1697). Bit 6, same numbering both
/// sides. Trash SEMANTICS landed in task 1698 (ruling: full trash sync —
/// the trash-container reparent maps to the server trash op).
pub(super) const CAP_TRASH: u32 = 1 << 6;

/// Deliberately short — see [`macos_ipc_socket_path_in`]'s doc comment.
#[cfg(target_os = "macos")]
pub(super) const MACOS_IPC_SOCKET_FILENAME: &str = "ipc.sock";
