//! `types` items split out of `state_db.rs`.

use super::*;

/// Server completion is independent from native identity stamping. This journal
/// survives queue removal, restart and failed proof unlink.
#[derive(Debug, Clone, PartialEq)]
pub struct UploadFinalization {
    pub op_id: String,
    pub local_file_id: String,
    pub server_file_id: String,
    pub target_path: String,
    pub payload_path: String,
    pub stamped: bool,
    /// Task 2270 (spec R2): the reason label this row is held for review (`row_gone`, `moved`, `unreadable`,
    /// `other_file`, `partly_on_disk`, `platform_error`), or `None` while it is pending. Never a path or a name.
    pub review: Option<String>,
}

/// High-level sync status for a single file. Maps 1:1 to the icon
/// overlays rendered by the platform extensions.
#[derive(Debug, Clone, PartialEq)]
pub enum FileStatus {
    CloudOnly,
    Downloading,
    Local,
    Uploading,
    Conflict,
    Error,
    /// A locally-deleted file whose server-trash is still pending. The on-disk
    /// placeholder is already gone (the user deleted it); the row is kept ONLY
    /// so the queued `TrashFile` op stays coherent with it and so the Windows
    /// placeholder seeder (`populate_placeholders`, which only mints for
    /// `CloudOnly`) does NOT re-create the disk placeholder before the trash
    /// round-trips — the "deleted file comes back" bug (task 0802). The
    /// `TrashFile` op deletes this row on success; if the trash permanently
    /// fails the row stays `Trashing` (recoverable — the file still exists on
    /// the server) rather than reappearing on disk.
    Trashing,
}

impl FileStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            FileStatus::CloudOnly => "cloud_only",
            FileStatus::Downloading => "downloading",
            FileStatus::Local => "local",
            FileStatus::Uploading => "uploading",
            FileStatus::Conflict => "conflict",
            FileStatus::Error => "error",
            FileStatus::Trashing => "trashing",
        }
    }
    pub(super) fn from_str(s: &str) -> Self {
        match s {
            "cloud_only" => FileStatus::CloudOnly,
            "downloading" => FileStatus::Downloading,
            "local" => FileStatus::Local,
            "uploading" => FileStatus::Uploading,
            "conflict" => FileStatus::Conflict,
            "trashing" => FileStatus::Trashing,
            _ => FileStatus::Error,
        }
    }
}

pub const PERMISSION_READ: i64 = 1 << 0;

pub const PERMISSION_WRITE: i64 = 1 << 1;

pub const PERMISSION_SHARE: i64 = 1 << 2;

pub const PERMISSION_OWNER: i64 = 1 << 3;

#[derive(Debug, Clone, PartialEq)]
pub enum Namespace {
    MyFiles,
    SharedWithMe,
    Offline,
    Conflicts,
}

impl Namespace {
    pub(super) fn as_str(&self) -> &'static str {
        match self {
            Namespace::MyFiles => "my_files",
            Namespace::SharedWithMe => "shared_with_me",
            Namespace::Offline => "offline",
            Namespace::Conflicts => "conflicts",
        }
    }

    pub(super) fn from_str(s: &str) -> Self {
        match s {
            "shared_with_me" => Namespace::SharedWithMe,
            "offline" => Namespace::Offline,
            "conflicts" => Namespace::Conflicts,
            _ => Namespace::MyFiles,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ItemKind {
    File,
    Folder,
}

impl ItemKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ItemKind::File => "file",
            ItemKind::Folder => "folder",
        }
    }

    // Infallible (unknown text is a file), so it is not `FromStr`.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s {
            "folder" => ItemKind::Folder,
            _ => ItemKind::File,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PinState {
    Inherit,
    Pinned,
    Unpinned,
}

impl PinState {
    pub(super) fn as_str(&self) -> &'static str {
        match self {
            PinState::Inherit => "inherit",
            PinState::Pinned => "pinned",
            PinState::Unpinned => "unpinned",
        }
    }

    pub(super) fn from_str(s: &str) -> Self {
        match s {
            "pinned" => PinState::Pinned,
            "unpinned" => PinState::Unpinned,
            _ => PinState::Inherit,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum OperationKind {
    HydrateFile,

    PinTree,
    UploadVersion,
    UploadFile,
    CreateFolder,
    RenameFile,
    MoveFile,
    TrashFile,
    RestoreFile,
    RestoreVersion,
}

impl OperationKind {
    pub(super) fn as_str(&self) -> &'static str {
        match self {
            OperationKind::HydrateFile => "hydrate_file",
            OperationKind::PinTree => "pin_tree",
            OperationKind::UploadVersion => "upload_version",
            OperationKind::UploadFile => "upload_file",
            OperationKind::CreateFolder => "create_folder",
            OperationKind::RenameFile => "rename_file",
            OperationKind::MoveFile => "move_file",
            OperationKind::TrashFile => "trash_file",
            OperationKind::RestoreFile => "restore_file",
            OperationKind::RestoreVersion => "restore_version",
        }
    }

    pub(super) fn from_str(s: &str) -> Self {
        match s {
            "hydrate_file" => OperationKind::HydrateFile,
            "pin_tree" => OperationKind::PinTree,
            "upload_version" => OperationKind::UploadVersion,
            "create_folder" => OperationKind::CreateFolder,
            "rename_file" => OperationKind::RenameFile,
            "move_file" => OperationKind::MoveFile,
            "trash_file" => OperationKind::TrashFile,
            "restore_file" => OperationKind::RestoreFile,
            "restore_version" => OperationKind::RestoreVersion,
            _ => OperationKind::UploadFile,
        }
    }
}

/// Task 1697: what changed about an item, for the File Provider change log.
/// `Reparented` exists because the materialized-set filter (Apple's contract,
/// `NSFileProviderReplicatedExtension.h`) tests "old OR new parent is
/// materialized" for a MOVE — a plain `Modified` row cannot carry the old
/// parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FpChangeKind {
    Created,
    Modified,
    Deleted,
    Reparented,
    /// Whether the item is kept on this Mac changed (on or off), or Finder must know it for something kept in it. The
    /// extension reports it whatever folder it is in.
    Kept,
}

impl FpChangeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            FpChangeKind::Created => "created",
            FpChangeKind::Modified => "modified",
            FpChangeKind::Deleted => "deleted",
            FpChangeKind::Reparented => "reparented",
            FpChangeKind::Kept => "kept",
        }
    }

    /// The word in the log's `kind` column. A version before 0.9.4 reads no page of the log with a word it does not know,
    /// so [`Self::Kept`] is written as `modified`, with the row's `kept` column set, which such a version does not read.
    pub(super) fn stored(self) -> (&'static str, Option<bool>) {
        match self {
            FpChangeKind::Kept => (FpChangeKind::Modified.as_str(), Some(true)),
            kind => (kind.as_str(), None),
        }
    }

    /// The change a row of the log says ([`Self::stored`]). A word of a later version is a change of the item like any
    /// other: one row must never keep the rest of the log from Finder.
    pub(super) fn from_stored(kind: &str, kept: Option<bool>) -> Self {
        match kind {
            "created" => FpChangeKind::Created,
            "deleted" => FpChangeKind::Deleted,
            "reparented" => FpChangeKind::Reparented,
            _ if kept == Some(true) => FpChangeKind::Kept,
            _ => FpChangeKind::Modified,
        }
    }
}

/// How the change log names the TOP level as the parent a MOVE left (`old_parent_id`), where a writer knows the item was
/// there: the File Provider's own name for its root container. The extension's materialized-set filter reads it as the
/// root (always held), the root container's own change enumeration sees the item go, and a signal for the move is never
/// skipped for it (fix-all 2, item 12: a file moved from the top into a folder Finder never listed was dropped at
/// both). A plain `None` still means "no parent known": a new row is logged before its parent is written.
pub const FP_LOG_TOP: &str = "NSFileProviderRootContainerItemIdentifier";

/// How the change log names the Trash as the folder an item left: the File Provider's own name for its Trash container,
/// which is always held too.
pub(super) const FP_LOG_TRASH: &str = "NSFileProviderTrashContainerItemIdentifier";

/// One change-log row returned by [`StateDb::list_file_changes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// Opaque, strictly-ascending change-log cursor (also what `seq` stores).
    pub seq: i64,
    pub file_id: String,
    pub kind: FpChangeKind,
    /// Parent BEFORE the change (recorded at record time; survives the row).
    pub old_parent_id: Option<String>,
    /// Parent AFTER the change — read from the `files` row at record time.
    /// For a `Deleted` item this is the parent it was deleted FROM (the row is
    /// already gone by the time the consumer reads the log). The Swift
    /// enumerator maps this onto `parentItemIdentifier`.
    pub new_parent_id: Option<String>,
}

/// 0.9.3: the `last_error` of a change that stopped because its folder is in the Trash here. Written only then, so a
/// change that has it and a live folder is one whose folder was restored.
pub const STOPPED_PARENT_TRASHED: &str = "parent_trashed";

/// 0.9.4: the `last_error` of a rename or move an older version could not send, of an item that was renamed or moved
/// elsewhere since: it was not sent, and the account keeps the newer name or place. Also of one that is given up and no
/// longer says where the item is on this PC.
pub const STOPPED_RENAMED_ELSEWHERE: &str = "renamed_elsewhere";

/// 0.9.4: the `last_error` of a change the account cannot take now, which is tried again with a growing wait: there is
/// no room for it, or the account takes no changes (an unpaid invoice, a plan that ended). "Not sent" groups by these.
pub const WAITS_FOR_SPACE: &str = "quota_exceeded";
pub const WAITS_FOR_ACCOUNT: &str = "account_refused";
/// The `last_error` of a change that was not sent because the key of its item is not on this device yet. It is asked
/// again on the queue's backoff.
pub const WAITS_FOR_ITEM_KEY: &str = "item_key_not_here";
/// The `last_error` of an upload the server did not open because another upload of the file is not finished.
pub const WAITS_FOR_OTHER_UPLOAD: &str = "upload_in_progress";
/// 0.9.4: the `last_error` of a trash of an item somebody else shared of which no try reached the server: each one met
/// no connection. It can be taken back as one that was never tried. The next failure of another kind takes its place.
pub const NO_CONNECTION: &str = "no_connection";
/// 0.9.8: the `last_error` of a change whose last try got no answer: no connection, or one that broke off. The next start tries it at once
/// ([`StateDb::engine_start_repair`]). For a trash it says nothing about whether the server heard it; only [`NO_CONNECTION`] does.
pub const WAITS_FOR_LINE: &str = "network_unreachable";

/// A row removed by [`StateDb::prune_absent`] (task 0806). Carries the minimum
/// needed to locate and delete the row's on-disk Cloud Files placeholder on
/// Windows: the `file_id` (for logging / dedupe), the server-relative `path`
/// (joined onto the sync root the same way `populate_placeholders` builds it),
/// and `is_dir` (a folder placeholder is removed with `remove_dir_all`, a file
/// with `remove_file`). Previously `prune_absent` returned only `Vec<String>`
/// (file_ids), which the snapshot reconcile path could LOG but not act on — so
/// the placeholder lingered in Explorer (the ghost-file bug).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunedRow {
    pub file_id: String,
    pub path: String,
    pub is_dir: bool,
    /// Task 1640 (review N2): the file's agreed content when the row was read (a pruned row is
    /// gone from the table by the time its entry is removed).
    pub local_hash: Option<String>,
    /// Task 1640 (review N1): the hash of the one version the range fetches served, when it was one.
    /// Desktop 0.8.15: read only when that version is known (`fetched_min_version > 0`, as
    /// `fetched_content` reads it). A file of unknown content (`-1`, `-2`) can still carry a hash
    /// a fold left, which is no agreed content; with the start-up guard now running beside the
    /// engine, a remote deletion may reach such a file before the guard has marked it, and the
    /// platform's in-sync state is then not trusted for it.
    pub fetched_hash: Option<String>,
    /// 0.9.3: the row was in the Trash when it was read (`Trashing`): its name was free, so the entry at its path is
    /// another item's unless that entry's placeholder names this one.
    pub was_trashing: bool,
    /// 0.9.4: where the item's entry is in the sync folder, when that is not at `path` (`moved_places`; read with the
    /// row, whose line goes with it).
    pub disk: Option<String>,
}

impl PrunedRow {
    /// Where the item's entry is in the sync folder.
    pub fn entry_path(&self) -> &str {
        self.disk.as_deref().unwrap_or(&self.path)
    }
}

/// `remote_updated_at` of a row the account has while its time is not known (an older version could not read it): above
/// 0, which means that the account does not have the row, and below every real time.
pub const SERVER_TIME_UNKNOWN: i64 = 1;

/// Whether `secs` is a real date: not 0 and not [`SERVER_TIME_UNKNOWN`], which are never shown as 1 January 1970.
pub fn date_is_known(secs: i64) -> bool {
    secs > SERVER_TIME_UNKNOWN
}

/// One row in the `files` table.
#[derive(Debug, Clone)]
pub struct FileEntry {
    pub file_id: String,
    pub path: String,
    pub status: FileStatus,
    pub size_bytes: i64,
    /// Seconds since Unix epoch. Conflated meaning today: usually the
    /// server's `updated_at` from the last sweep, but Task 10's
    /// conflict detector overwrites this with `now` when it flips a
    /// file to `Conflict` so the auto-resolution deadline (Task 13)
    /// can read it as "detected_at." This conflation is acceptable
    /// for MVP — the value is only meaningful in the context of the
    /// row's current `status`.
    pub modified_at: i64,
    pub content_hash: Option<String>,
    /// Server's `updated_at` snapshot at the time we last considered
    /// this file fully synced (status transitioned to `Local`). Used
    /// by [`crate::engine_bridge::syncflow`]'s `sync_tick` as the "base version"
    /// in [`crate::conflict`]'s `is_conflict`: a remote `updated_at` past
    /// this value means a sibling device has touched the file since
    /// our last sync.
    ///
    /// Defaults to `0` for rows that pre-date this column — those
    /// will look like "remote always changed" until the next
    /// successful sync re-anchors them, which is the safe direction
    /// (over-detect rather than miss a real conflict).
    pub remote_updated_at: i64,
    /// Server UUID of this row's parent folder, or `None` at the vault
    /// root. **Read-only on `FileEntry`**: it is populated from the
    /// `files.parent_id` column by the SELECT mappers below, but
    /// [`StateDb::upsert_file`] does NOT write it — the parent linkage
    /// (and `item_kind`) is owned by [`StateDb::set_file_contract_state`]
    /// via [`FileContractState`], which every metadata sweep calls right
    /// after `upsert_file`. Exposing it here lets
    /// [`crate::windows_cf`]'s `populate_placeholders` order parents-before-
    /// children and place nested placeholders without an N+1 contract fetch.
    pub parent_id: Option<String>,
    /// Whether this row is a folder or a file. **Read-only on `FileEntry`**
    /// for the same reason as [`Self::parent_id`]: read from the
    /// `files.item_kind` column, written only via
    /// [`StateDb::set_file_contract_state`]. The Windows Cloud Files layer
    /// uses it to mint a DIRECTORY placeholder (vs a file placeholder) so
    /// folders are real, openable directories in Explorer.
    pub item_kind: ItemKind,
}

impl FileEntry {
    /// True if this row is a folder. Used by the Windows Cloud Files
    /// placeholder seeder to decide between a directory and a file
    /// placeholder.
    pub fn is_dir(&self) -> bool {
        self.item_kind == ItemKind::Folder
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileContractState {
    pub file_id: String,
    pub namespace: Namespace,
    pub parent_id: Option<String>,
    pub shared_root_id: Option<String>,
    pub share_id: Option<String>,
    pub owner_email: Option<String>,
    pub permission_bits: i64,
    pub item_kind: ItemKind,
    pub content_type: Option<String>,
    pub current_version: i64,
    pub current_object_version_id: Option<String>,
    pub local_base_version: i64,
    pub local_hash: Option<String>,
    pub cache_path: Option<String>,
    pub cache_bytes: i64,
    pub pin_state: PinState,
    pub inherited_pin_state: PinState,
    pub last_sync_at: i64,
}

impl FileContractState {
    pub fn effective_pin_state(&self) -> PinState {
        match self.pin_state {
            PinState::Inherit => self.inherited_pin_state.clone(),
            _ => self.pin_state.clone(),
        }
    }

    pub fn can_read(&self) -> bool {
        self.permission_bits & PERMISSION_READ != 0
    }

    pub fn can_write(&self) -> bool {
        self.permission_bits & PERMISSION_WRITE != 0
    }

    pub fn is_shared(&self) -> bool {
        self.namespace == Namespace::SharedWithMe
    }

    /// What somebody shared itself (a folder, or a single file), not something in a shared folder: its owner's to delete.
    pub fn is_share_root(&self) -> bool {
        self.is_shared() && self.shared_root_id.as_deref() == Some(self.file_id.as_str())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RevokedSharedCache {
    pub file_id: String,
    pub cache_path: Option<String>,
}

/// Result of [`StateDb::purge_all_local_state`] (task 1538): every queued
/// operation and cached plaintext path that was cleared from the DB, for the
/// caller to delete from disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalStatePurge {
    /// Number of `operation_queue` rows deleted.
    pub queued_ops_purged: usize,
    /// Staged plaintext payload paths (`stage_finder_payload`) from the
    /// deleted `operation_queue` rows — the on-disk file at each path must
    /// still be removed by the caller.
    pub payload_paths: Vec<String>,
    /// Every `files.cache_path` that was cleared — the on-disk file at each
    /// path must still be removed by the caller.
    pub cache_paths: Vec<String>,
    /// `(file_id, server_relative_path)` for every row that was in `local`
    /// status (task 1538 Codex P1) — captured BEFORE the status flip, so a
    /// Windows Cloud Files placeholder (whose plaintext lives in the sync
    /// root, not at `cache_path`) can still be found and dehydrated/removed
    /// by the caller even though `cache_paths` above never pointed at it.
    /// Present regardless of platform (the query itself is cross-platform);
    /// only the Windows caller acts on it.
    pub local_placeholder_paths: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalActivityKind {
    MovedToTrash,
    Restored,
    /// Task 1640: a file deleted elsewhere held changes this device had not sent; they were kept
    /// as a copy beside it (`file_name` is the copy's).
    KeptLocalCopy,
    /// 0.9.10: a change or a new item of a share that ended is in the account's own files now.
    TakenHome,
}

impl LocalActivityKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            LocalActivityKind::MovedToTrash => "moved_to_trash",
            LocalActivityKind::Restored => "restored",
            LocalActivityKind::KeptLocalCopy => "kept_local_copy",
            LocalActivityKind::TakenHome => "taken_home",
        }
    }

    pub(super) fn from_str(s: &str) -> Self {
        match s {
            "restored" => LocalActivityKind::Restored,
            "kept_local_copy" => LocalActivityKind::KeptLocalCopy,
            "taken_home" => LocalActivityKind::TakenHome,
            _ => LocalActivityKind::MovedToTrash,
        }
    }
}

/// Task 1640 (review F5): why a file deleted elsewhere was kept on this PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptReason {
    /// It held changes not sent: they are kept as a copy (`copy_path`).
    Copy,
    /// Only part of it was on this PC, out of sync: it stays where it is.
    PartlyLocal,
    /// It was open (in use), so it could not be removed yet; a later tick removes it.
    InUse,
    /// It held changes not sent, and they could not be copied: it stays where it is.
    CopyFailed,
}

impl KeptReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::PartlyLocal => "partly_local",
            Self::InUse => "in_use",
            Self::CopyFailed => "copy_failed",
        }
    }

    pub(super) fn from_str(value: &str) -> Self {
        match value {
            "partly_local" => Self::PartlyLocal,
            "in_use" => Self::InUse,
            "copy_failed" => Self::CopyFailed,
            _ => Self::Copy,
        }
    }
}

/// Task 1640 (review N9, N13): a kept copy to record, [`StateDb::record_kept_copy`].
#[derive(Debug, Clone)]
pub struct KeptCopyInput<'a> {
    pub original_file_id: &'a str,
    pub original_path: &'a str,
    pub copy_path: &'a str,
    pub copied_hash: &'a str,
    pub original_removed: bool,
    pub reason: KeptReason,
    pub kept_at: i64,
}

/// Task 1640 (review N9, N13): one kept copy (paths relative to the sync root, '/'-joined).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptCopy {
    pub id: i64,
    pub original_file_id: String,
    pub original_path: String,
    pub copy_path: String,
    pub copied_hash: String,
    pub original_removed: bool,
    pub reason: KeptReason,
    pub kept_at: i64,
}

impl KeptCopy {
    /// Task 1640 (review F7): whether the person may dismiss its entry: nothing waits to be
    /// removed, or only part of the file was on this PC and the rest can no longer be fetched,
    /// so no tick will ever resolve it.
    pub fn dismissable(&self) -> bool {
        self.original_removed || self.reason == KeptReason::PartlyLocal
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalActivityEventInput {
    pub event_type: LocalActivityKind,
    pub file_id: Option<String>,
    pub file_name: String,
    pub rel_path: Option<String>,
    pub occurred_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalActivityEvent {
    pub id: i64,
    pub event_type: LocalActivityKind,
    pub file_id: Option<String>,
    pub file_name: String,
    pub rel_path: Option<String>,
    pub occurred_at: i64,
}

/// One finished transfer, for the popover's "Recent activity" (task 1683 slice 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferActivityInput {
    /// `"up"` (uploaded) or `"down"` (downloaded).
    pub direction: &'static str,
    pub file_id: Option<String>,
    pub file_name: String,
    pub rel_path: Option<String>,
    pub bytes: i64,
    pub occurred_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferActivity {
    pub id: i64,
    pub direction: String,
    pub file_id: Option<String>,
    pub file_name: String,
    pub rel_path: Option<String>,
    pub bytes: i64,
    pub occurred_at: i64,
}

/// What is waiting to transfer, read in one locked pass (task 1683 slice 2).
/// `upload_files` counts queued upload operations that are due to run (`next_retry_at` has
/// come, not paused, attempts left), so an upload sitting out a retry backoff is not a file
/// left; `download_*` counts rows currently `downloading`. The bytes are
/// the plaintext sizes of those files' rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransferBacklog {
    pub upload_files: u32,
    pub upload_bytes: u64,
    pub download_files: u32,
    pub download_bytes: u64,
    /// Every queued operation (renames, trashes and uploads), paused or not.
    pub queued_ops: u32,
    /// Queued operations paused because the account is over its storage quota.
    pub paused_for_quota: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingOperation {
    pub op_id: String,
    pub kind: OperationKind,
    pub file_id: Option<String>,
    pub parent_id: Option<String>,
    pub target_path: Option<String>,
    pub metadata_json: Option<String>,
    pub payload_path: Option<String>,
    pub base_version: Option<i64>,
    pub base_object_version_id: Option<String>,
    pub attempts: i64,
    pub max_attempts: i64,
    pub next_retry_at: i64,
    pub last_error: Option<String>,
    /// Origin known-folder key (task 0811) when this op was enqueued by the
    /// known-folder backup mirror/upload (e.g. `"music"`); `None` for every
    /// normal user-initiated op. Disabling a folder's backup deletes exactly the
    /// queue rows carrying its key — see [`StateDb::purge_backup_source_ops`].
    pub backup_source_key: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// LD-0113: who queued an op (`operation_queue.origin`). A `Backup` op uploads a file from the person's own folder,
/// where it is: the file is in `source_path`, which only [`BackupUploadOp`] carries, and `payload_path` is NULL (the
/// schema's triggers refuse anything else). Every other op is `Sync`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpOrigin {
    Sync,
    Backup,
}

impl OpOrigin {
    pub(super) fn from_db(value: &str) -> Self {
        match value {
            "backup" => OpOrigin::Backup,
            _ => OpOrigin::Sync,
        }
    }
}

/// LD-0113: a backup upload to queue (`StateDb::enqueue_backup_upload`). The name is sealed by the caller for
/// `file_id`, the id this device minted for the new server file.
#[derive(Debug, Clone)]
pub struct NewBackupUpload<'a> {
    pub op_id: &'a str,
    /// `beebeeb_types::backup::Category::key()`: also the op's `backup_source_key`, so turning the folder off purges it.
    pub category: &'a str,
    /// The `/`-joined path inside the backed-up folder (NFC).
    pub key: &'a str,
    pub source_path: &'a Path,
    /// The new server file's minted id, or for a `Changed` upload the paired record's `remote_id`: the upload then
    /// adds a version to that file (plan Amendment 1 item 11), never a second file.
    pub file_id: &'a str,
    /// `true` for a `Changed` upload (a new version of `file_id`).
    pub replace: bool,
    /// The paired record's key, re-keyed or dropped when the upload completes (spec Amendment 5 item 4).
    pub record_key: Option<&'a str>,
    pub parent_id: &'a str,
    pub name_encrypted: &'a str,
    pub content_type: Option<&'a str>,
    /// The fingerprint the pass saw. The uploader takes its own before the first chunk.
    pub queued: beebeeb_backup::Fingerprint,
    pub now: i64,
}

/// LD-0113 Task D4: where this account's backup lives on the server, resolved once and cached: the Backups root and
/// this device's folder under it (core's `find_device_folder`), with the folder's name as the server has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupLayout {
    pub root_id: String,
    pub device_folder_id: String,
    pub device_folder_name: String,
}

/// LD-0113: a backup that was turned off on this device, and why (spec §4.2 rule 11; Amendment 12's reasons come
/// with LD-0121). The Backups screen shows it with "Back up again".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupStop {
    pub category: String,
    /// Core's `BackupStopReason` wire string (LD-0139); a row a development build wrote before it
    /// (`device_deleted`, `category_deleted`) reads as `unknown`.
    pub reason: String,
    pub at_ms: i64,
}

/// LD-0139: a backup's marks for core's `backup_pass_gate_v2` (spec Amendments 12, 12c and 12d).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupPassMark {
    /// The `Date` (server clock) of the notices check of its last pass; `None` before its first pass.
    pub last_pass_at_ms: Option<i64>,
    /// When the person turned it on or chose "Back up again" (this device's clock); `None` when not known.
    pub setup_at_ms: Option<i64>,
    /// The notice ids its last pass acknowledged (core's answer), sorted; empty before its first pass. A stored set
    /// that cannot be read is empty: a notice counted twice shows a stop twice, a notice skipped refills the account.
    pub acknowledged: Vec<String>,
}

/// LD-0139 (spec Amendment 12d): what one pass's gate leaves for a backup, in one write: its new `last_pass_at_ms`
/// (the notices check's `Date`, server clock) and the notice ids it acknowledged (core's answer, which replaces the
/// stored set).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupPassRecord {
    pub category: String,
    pub last_pass_at_ms: i64,
    pub acknowledged: Vec<String>,
}

/// LD-0139: backups that one decision turns off, written in ONE transaction
/// ([`crate::state_db::StateDb::record_backup_stops`]).
#[derive(Debug, Clone, Copy)]
pub struct BackupStopWrite<'a> {
    /// Core's `BackupStopReason` wire string.
    pub reason: &'a str,
    pub at_ms: i64,
    /// The backups that turn off: each gets its stop row and forgets its category folder.
    pub categories: &'a [String],
    /// The device folder is gone: the layout is forgotten too.
    pub clear_layout: bool,
    /// When a pass's gate decided the stop, each stopped backup's marks (spec Amendment 12d: the stops, the new
    /// `last_pass_at_ms` and the acknowledged set in the same write). Empty for a stop the pass itself found (rule 11).
    pub marks: &'a [BackupPassRecord],
}

/// What [`StateDb::enqueue_backup_upload`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupEnqueue {
    /// Queued under this op id.
    Queued(String),
    /// An op for this (account, category, key) is already queued; nothing was added (`BackupHost::enqueue_upload`
    /// is idempotent per key). Its id.
    AlreadyQueued(String),
    /// No account owner is recorded (R10): nothing is queued for nobody.
    NoOwner,
    /// The key already has a `BackedUp` record with this size and `modified_ms` (an upload that completed after the
    /// pass read the records): nothing is queued (`BackupHost::enqueue_upload`).
    AlreadyBackedUp,
}

/// LD-0113: one queued backup upload, as only the backup uploader reads it. Never a [`PendingOperation`]: the
/// generic queue readers cannot see `source_path`, so none of them can treat it as a copy desktop owns.
#[derive(Debug, Clone, PartialEq)]
pub struct BackupUploadOp {
    pub op_id: String,
    pub category: String,
    pub key: String,
    /// The person's own file. Opened read-only; never written, moved, renamed, truncated or deleted.
    pub source_path: std::path::PathBuf,
    pub file_id: String,
    /// A new version of `file_id` (a `Changed` upload), not a new file.
    pub replace: bool,
    /// The paired record's key (see [`NewBackupUpload::record_key`]).
    pub record_key: Option<String>,
    pub parent_id: String,
    pub name_encrypted: String,
    pub content_type: Option<String>,
    /// `backup_records.account_owner` of the account it was queued for.
    pub account_owner: String,
}

/// LD-0113: a backup op's server upload session, kept so a retry resumes instead of minting a second server row.
/// It holds no path: the source is the op's, and the fingerprint says which bytes the acknowledged chunks are of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupUploadResume {
    pub op_id: String,
    pub server_file_id: String,
    pub upload_session_id: String,
    pub object_version_id: String,
    pub chunk_size_bytes: i64,
    pub chunk_count: i64,
    pub acked_chunks: i64,
    /// `beebeeb_core::chunk_stream::ChunkFormat::as_u8` of the writer that opened the session (core's `resume_policy`).
    pub chunk_format: u8,
    pub fingerprint: beebeeb_backup::Fingerprint,
}

/// Persisted resumable upload session for one queued upload op (flow 7).
/// See the `upload_resume` table in [`StateDb::open`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadResume {
    pub op_id: String,
    pub payload_path: String,
    pub payload_size: i64,
    pub payload_mtime_ns: i64,
    pub upload_session_id: String,
    pub server_file_id: String,
    pub object_version_id: String,
    pub chunk_size_bytes: i64,
    pub chunk_count: i64,
    /// Chunks `0..acked_chunks` were acknowledged (2xx) by the server.
    pub acked_chunks: i64,
    /// The post-init `PATCH /files/{id}` (encrypted name/parent) succeeded.
    pub metadata_applied: bool,
    /// The op created a NEW server file (no prior version): on abandonment
    /// its `is_uploading` row is an orphan the client may trash.
    pub is_create: bool,
    /// SF-0001 (L13): the session was opened under an id the desktop itself
    /// chose. Every session created by the new code sets this; a CREATE row
    /// written by an older version (server-chosen id) has `false` and must
    /// never be resumed.
    pub self_minted: bool,
    /// 0.9.11: the session was opened for direct uploads (straight to storage). A session never
    /// changes its way: the missing parts go the way it was opened.
    pub direct: bool,
    /// §8.6 rule 1: the version `complete` produced, recorded before any local
    /// bookkeeping. A row with it is never abandoned and lands without the network.
    pub completed_version: Option<i64>,
    /// The object version id that completion produced.
    pub completed_object_version_id: Option<String>,
    /// The server's `mime_type` in that completion: the landing's fallback content type.
    pub completed_mime_type: Option<String>,
}

/// Who queued a File Provider upload: this build's accept, or an earlier build (spec §10.2).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOrigin {
    /// Minted by the round-4 accept transaction: its bytes are the ones its token names.
    Minted,
    /// Queued by an earlier build, given a write id at engine start (spec §10.2).
    EarlierBuild,
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
impl WriteOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            WriteOrigin::Minted => "minted",
            WriteOrigin::EarlierBuild => "earlier_build",
        }
    }

    pub fn from_db(value: Option<&str>) -> Option<Self> {
        match value? {
            "minted" => Some(WriteOrigin::Minted),
            "earlier_build" => Some(WriteOrigin::EarlierBuild),
            _ => None,
        }
    }
}

/// The round-4 columns of one File Provider upload op. `PendingOperation` is
/// deliberately unchanged (52 literal construction sites); these columns are read
/// and written only by the dedicated round-4 functions.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinderWrite {
    pub write_id: String,
    pub origin: WriteOrigin,
    pub after_write_id: Option<String>,
    /// 0: the base is known. n >= 1: waiting for a snapshot, after n - 1
    /// successful snapshots that gave no base for the file (spec §6.3.3).
    pub base_pending: i64,
}

/// Everything the payload builder needs, read in one locked call (spec §5.3).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Debug, Clone)]
pub struct ItemPresentation {
    pub contract: FileContractState,
    pub held: Option<crate::write_token::HeldWrite>,
    /// An op carries `held.write_id`, in any state, parked included.
    pub held_write_queued: bool,
    /// A Finder upload of this file exists that has not parked (spec §9.1).
    pub unparked_finder_upload: bool,
    /// A Finder upload of this file has parked (attempts used up, spec §9.1).
    pub parked_finder_upload: bool,
    /// The newest server name could not be read; the row shows an older one.
    pub name_unreadable: bool,
    /// Only the tests read it (production never did, and macOS warned on the unread field):
    /// the flag exists in a test build alone.
    #[cfg(any(test, feature = "test-support"))]
    pub version_filled: bool,
}

/// One queued operation as a sign-out reads it (spec 2026-10-10 §2, W2): every op but a hydrate or a
/// pin, with its file's path and whether its upload has a recorded completion.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Debug, Clone, PartialEq)]
pub struct WaitingRow {
    pub op_id: String,
    pub kind: OperationKind,
    pub file_id: Option<String>,
    pub file_path: Option<String>,
    pub payload_path: Option<String>,
    pub origin: Option<WriteOrigin>,
    /// The queue's order (`rowid`): higher was queued later.
    pub queue_order: i64,
    pub attempts: i64,
    pub max_attempts: i64,
    pub paused: bool,
    /// `upload_resume.completed_version` is set: the server has these bytes (§8 item 3).
    pub completed: bool,
    /// It stopped because its folder was in the Trash, and goes on once that is live again: the account refused nothing.
    pub waits_for_folder: bool,
}

/// Spec 2026-10-10 §5.2 step 8: what the purge guard read. `unkept`: waiting changes the keep step did not keep or
/// acknowledge (the purge refuses). `waiting_payloads`: every waiting write's staged copy, deleted last (W13).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PurgeGuardRead {
    pub unkept: Vec<String>,
    pub waiting_payloads: Vec<String>,
}

/// Spec 2026-10-10 §5.2 step 6: what a fenced Finder enqueue did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinderEnqueue {
    Queued,
    /// A sign-out closed Finder accepts: nothing was written.
    AcceptsClosed,
}

/// What a queued Finder or sync-folder change does to its item's row, in the transaction that queues it
/// ([`StateDb::enqueue_finder_change`]).
#[derive(Debug, Clone, Copy)]
pub enum QueuedRow<'a> {
    /// Nothing: a rename or move whose row follows the server's answer.
    Unchanged,
    /// A create's row, so a refused create leaves no row behind.
    New {
        entry: &'a FileEntry,
        parent_id: Option<&'a str>,
    },
    /// An edit: the row is `Uploading` and describes the bytes the op holds.
    Written {
        file_id: &'a str,
        size_bytes: i64,
        modified_at: i64,
    },
    /// A delete in Finder or the sync folder: the row and everything in it.
    TrashedWithContents { file_id: &'a str },
}

/// A successor's direct predecessor, as the claim reads it (spec §8.4).
pub(super) struct Predecessor {
    pub(super) op_id: String,
    pub(super) kind: String,
    pub(super) parent_id: Option<String>,
    pub(super) target_path: Option<String>,
    pub(super) metadata_json: Option<String>,
    pub(super) payload_path: Option<String>,
    pub(super) base_version: Option<i64>,
    pub(super) base_object_version_id: Option<String>,
    pub(super) after_write_id: Option<String>,
    pub(super) base_pending: i64,
    pub(super) attempts: i64,
    pub(super) max_attempts: i64,
    pub(super) origin: Option<WriteOrigin>,
    /// Its `complete` answered and the resume row recorded it (§8.6 rule 1).
    pub(super) completed: bool,
    /// Why it parked, as the park recorded it (`last_error_class`).
    pub(super) park_reason: Option<String>,
}

/// One File Provider content write, staged and described, for [`StateDb::accept_finder_write`].
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Debug)]
pub struct FinderAccept<'a> {
    pub op_id: &'a str,
    pub file_id: &'a str,
    pub kind: FinderAcceptKind<'a>,
    pub parent_id: Option<&'a str>,
    pub target_path: Option<&'a str>,
    pub metadata_json: &'a str,
    pub payload_path: &'a str,
    /// The staged copy's size and modification time (a modify's row takes them).
    pub size_bytes: i64,
    pub modified_at: i64,
    pub backup_source_key: Option<&'a str>,
    pub now: i64,
    /// Task 2190 ("Keep both", review-169 #3): a create that takes a parked write's place. In the
    /// same transaction, the parked op is checked (decidable, its file still at the version shown)
    /// and retired with the earlier ones it names ([`retire_with_its_chain_conn`]); if it is not decidable, nothing is written (`Moved`).
    pub retire_parked: Option<RetireParked<'a>>,
}

/// Task 2190: the parked write a create retires, and the version the person was shown.
#[derive(Debug, Clone, Copy)]
pub struct RetireParked<'a> {
    pub op_id: &'a str,
    pub shown_version: i64,
    /// The row of its file goes right after this: what the sync folder has of the change needs no copy.
    pub row_goes: bool,
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Debug)]
pub enum FinderAcceptKind<'a> {
    /// A new file: `row` is inserted in the same transaction.
    Create { row: &'a FileEntry },
    /// New bytes for an existing file, on the base identifier the system sent.
    Modify { incoming_base: Option<&'a str> },
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptOutcome {
    /// Queued. `decision` is `None` for a create.
    Queued {
        token: String,
        decision: Option<crate::write_token::BaseDecision>,
    },
    /// Queued and parked at once with its bytes (rule 6a′).
    ParkedAtOnce { token: String, reason: ParkReason },
    /// A modify of a file this database has no row for: nothing was written.
    UnknownItem,
    /// The staged copy's journal row is no longer an unfinished one: an engine-start sweep removed
    /// it with its copy between the copy and this transaction (spec §8.7 S6). Nothing was
    /// written; the write is retried.
    CopyGone,
    /// A sign-out closed Finder accepts after its engine stop (spec 2026-10-10 §15 question 3). Nothing was
    /// written; the write is retried, and macOS keeps the change until it is.
    AcceptsClosed,
    /// Task 2190: the parked write this create was to retire is no longer decidable. Nothing was
    /// written. `released` is never set here.
    ParkedMoved,
    /// Task 2190: queued, and the parked write retired in the same transaction; `released` is its
    /// staged copy, released in the journal, for the caller to unlink.
    QueuedRetiring { token: String, released: Option<String> },
    /// A modify of an item in the trash: its row is `Trashing`, or the system names the trash
    /// container as its parent (spec §7.2). Nothing was written; the save is refused.
    InTrash,
    /// A modify that would be queued after a queued write it may not follow
    /// ([`crate::write_token::ChainAfter`]). Nothing was written; the save is refused.
    BehindAnotherWrite,
}

/// Why a File Provider upload parked with its bytes kept (spec §11, "Parked").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParkReason {
    StaleBase,
    BaseUnknown,
    PayloadMissing,
    /// The staged copy is there, but its bytes are not the ones that were staged (M13).
    PayloadDamaged,
    PredecessorParked,
    PredecessorLost,
    RekeyFailed,
    /// The server refused the write with 403: waiting will not cure it, so it parks at once
    /// and presents read-only (§8.4).
    PermissionDenied,
}

impl ParkReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ParkReason::StaleBase => "stale_base",
            ParkReason::BaseUnknown => "base_unknown",
            ParkReason::PayloadMissing => "payload_missing",
            ParkReason::PayloadDamaged => "payload_damaged",
            ParkReason::PredecessorParked => "predecessor_parked",
            ParkReason::PredecessorLost => "predecessor_lost",
            ParkReason::RekeyFailed => "rekey_failed",
            ParkReason::PermissionDenied => "permission_denied",
        }
    }
}

/// Everything one landing writes (spec §8.6.2, §8.7 S1.2), for [`StateDb::apply_landing`].
#[derive(Debug)]
pub struct LandingInput<'a> {
    pub op_id: &'a str,
    /// The runner's claim. `None` is Keep Mine's inline run, outside the queue.
    pub claim_id: Option<&'a str>,
    /// A File Provider write's id. Everything the landing does beyond round 3 is keyed on it.
    pub write_id: Option<&'a str>,
    pub local_file_id: &'a str,
    pub server_file_id: &'a str,
    pub target_path: Option<&'a str>,
    pub parent_id: Option<&'a str>,
    /// The base the landed upload was sent with.
    pub landed_base: Option<i64>,
    /// The version and object version id the server's completion produced (§8.6.1).
    pub produced_version: i64,
    pub produced_object_version_id: &'a str,
    pub size_bytes: i64,
    pub content_type: Option<&'a str>,
    /// The server's `mime_type`: the fallback for `content_type`.
    pub mime_type: Option<&'a str>,
    /// The op's staged payload, marked `completed = 1` in the release journal on every platform.
    pub completed_payload: Option<&'a str>,
    /// The SHA-256 of that payload's plaintext, for a sync-folder upload (no write id): what this
    /// device now agrees with the server on (task 1640). `None` leaves the file's baseline unknown.
    pub completed_payload_hash: Option<&'a str>,
    /// The bytes that landed are the copy in the file's place: a sync-folder upload, or a macOS File
    /// Provider write that the system handed over. `false`: a save uploaded from a staged copy that never touched the
    /// place (the app's own, on every system): the place's copy keeps its own agreed version and content, so it reads
    /// as behind the version that landed.
    pub place_written: bool,
    /// Windows: a create's finalization journal row, written in the landing's own transaction
    /// so the op is never gone without it. `None` everywhere else.
    pub finalization: Option<&'a UploadFinalization>,
    pub now: i64,
}

/// What the landing did to the ops queued after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingOutcome {
    /// Successors parked because they could not be re-keyed (§8.6 rule 3).
    pub parked_successors: Vec<(String, ParkReason)>,
    /// Successors the chain step gave the produced version.
    pub resolved_successors: usize,
    /// Drive-complete win-04: the copy in the sync folder held this write's bytes (its `place_writes` record, taken
    /// by this landing): those bytes are now the agreed content of the version that landed.
    pub place_held_the_write: bool,
}

/// What a snapshot node's version did to the row (spec §6.3.2, the fill and the raise).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotVersion {
    Unchanged,
    /// The row was at 0: filled, `version_filled = 1`, and these ops got their base.
    Filled {
        resolved_ops: Vec<String>,
    },
    /// A newer version than the row's (I-3): the token clears through the predicate.
    Raised {
        old: i64,
        new: i64,
    },
    /// The node is mid-upload: the legacy init bumps the version first (FILES:2814-2830).
    SkippedUploading,
}

/// One op the runner may run now. Every later write for this attempt names `claim_id`
/// (spec §8.7 S2–S4).
#[derive(Debug, Clone)]
pub struct ClaimedOp {
    pub op: PendingOperation,
    /// LD-0113: a `Backup` claim runs the backup uploader only, never the sync-root upload, landing or cleanup.
    pub origin: OpOrigin,
    pub claim_id: String,
    pub write: Option<FinderWrite>,
    /// The claim handed a parked predecessor's role to this op (spec §8.4).
    pub took_over: Option<TookOver>,
}

/// A parked predecessor whose role its direct successor took at the claim (spec §8.4).
/// Its op and resume row are gone and its staged payload is journalled for release;
/// the caller unlinks the payload after the commit (S6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TookOver {
    pub parked_op_id: String,
    pub released_payload: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ClaimOutcome {
    /// The op is gone.
    Gone,
    /// 0.9.4: the trash of an item the server never had left the queue with that item, and nothing is sent: the staged
    /// copies released with it, to unlink.
    Dropped(Vec<String>),
    /// Not an attempt: an earlier content op of the same file is queued and has not parked.
    Wait,
    /// Not an attempt: the hand-over committed, and the successor itself must still wait
    /// (its inherited base is pending, or its inherited predecessor is queued).
    WaitAfterHandOver(TookOver),
    /// Boxed: the op is large and the other outcomes carry nothing.
    Claimed(Box<ClaimedOp>),
    /// Not an attempt: the claim parked the op with its bytes (spec §8.4, S5). A
    /// hand-over committed in the same transaction rides along.
    Parked {
        op_id: String,
        file_id: Option<String>,
        reason: ParkReason,
        took_over: Option<TookOver>,
    },
}

/// What engine start repaired (spec §8.7 S3, S6; §10.2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineStartRepair {
    pub claims_cleared: usize,
    /// Journalled payloads marked released that no op, resume row or Windows
    /// finalization references: the caller unlinks them.
    pub released_payloads: Vec<String>,
    /// A server-known file row is at version 0, so a snapshot was requested to learn
    /// its version (spec §6.3.2). Always `false` off macOS.
    pub resnapshot_requested: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum OperationPauseReason {
    Auth,
    Quota,
    Permission,
    Locked,
    /// Lead ruling, F9 review I-1 (spec 2026-10-06 R8, §5.6): paused for `auth` when the server said the vault key this
    /// Mac kept was no longer the account's. The names in these operations were encrypted under that key, so they are
    /// kept and never sent; no resume makes them due again.
    ///
    /// Built only by the macOS-only hold ([`StateDb::hold_operations_paused_for_auth_as_key_replaced`]); the `as_str`
    /// arm does not count as building it, so other platforms would report it never constructed.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    KeyReplaced,
    /// a change the ownership proof could not tie to this account's own data (a new item at
    /// the top level, or in a folder that is not proven its own, such as a shared one), found when Beebeeb adopted the
    /// data on this PC. It is never sent on its own: the person uploads it or keeps it on this PC only.
    FoundWhilePaused,
    /// Tasks 1888 + 2226 (spec D4, D8): the reconcile pass could not fold a folder made on this PC into its server twin
    /// safely (two twins, an op acting on it, parents that disagree, a busy twin), or a re-armed upload would make old
    /// content current. It waits; the next pass looks again.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    NeedsReview,
}

impl OperationPauseReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            OperationPauseReason::Auth => "auth",
            OperationPauseReason::Quota => "quota",
            OperationPauseReason::Permission => "permission",
            OperationPauseReason::Locked => "locked",
            OperationPauseReason::KeyReplaced => "key_replaced",
            OperationPauseReason::FoundWhilePaused => "found_while_paused",
            OperationPauseReason::NeedsReview => crate::held_queue::NEEDS_REVIEW,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueueDiagnostics {
    pub queued: i64,
    pub due: i64,
    pub paused: i64,
    pub by_kind: BTreeMap<String, i64>,
    pub paused_by_reason: BTreeMap<String, i64>,
    /// Last queue error with secrets, paths and known file/folder names removed
    /// (task 1685). A name the state DB does not know survives only if it is a
    /// standard error word or digits. See [`crate::diagnostic_redaction`].
    pub last_error: Option<String>,
    /// Closed-enum classification of `last_error`; cannot carry a name.
    pub last_error_code: Option<DiagnosticErrorCode>,
    /// Number of placeholders (`[path]`, `[name]`, `[redacted]`) written into
    /// `last_error`. `0` with a non-null `last_error` means nothing was removed.
    pub last_error_redactions: u32,
    pub last_error_class: Option<String>,
}
