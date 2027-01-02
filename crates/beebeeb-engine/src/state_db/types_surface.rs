//! `types` items a surface reads (queue summary, selective-sync row, bandwidth point), split out of `types.rs` for
//! the file-size ratchet. Unchanged.

use super::*;

/// What the Windows tray and Settings › Sync say about the queue (0.8.15): counts and dates only, never a name, a path
/// or an error text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct QueueHold {
    /// Not paused and not given up: due now, backing off, or being sent. On Windows and Linux, not one that waits for a
    /// held folder either (spec D7: those are `held`'s `waiting_for_folder`).
    pub waiting: i64,
    /// Not paused, but out of attempts: nothing retries them. Not one whose folder is in the Trash (`held`'s
    /// `folder_in_trash`), nor a rename of an item renamed elsewhere since (`renamed_elsewhere`).
    pub gave_up: i64,
    /// Paused, one group per reason (`PAUSE_REASON_LABELS`, anything else as `other`), ordered by reason. On Windows
    /// and Linux it also holds the computed `waiting_for_folder` group (spec D7), and `folder_in_trash`: the changes that
    /// stopped because their folder is in the Trash.
    pub held: Vec<HeldGroup>,
    /// Task 2414: downloads a pin queued (`hydrate_file`, `pin_tree`) that are paused or out of attempts: files meant to
    /// be on this computer that are not, and will not be by themselves. Never in the three counts above ("Not sent").
    pub not_downloaded: i64,
}

/// The operations paused for one reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldGroup {
    pub reason: String,
    pub count: i64,
    /// Unix seconds the oldest and newest of them were queued (0 = not recorded).
    pub oldest_at: i64,
    pub newest_at: i64,
}

/// One `files` row as the Selective sync tree reads it (0.8.15). A row the server never confirmed (a folder this PC
/// created whose `create_folder` never landed) has `current_version` 0 and `remote_updated_at` 0; a server row has one
/// of them set.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeRow {
    pub file_id: String,
    pub path: String,
    pub status: FileStatus,
    pub size_bytes: i64,
    pub parent_id: Option<String>,
    pub item_kind: ItemKind,
    pub current_version: i64,
    pub remote_updated_at: i64,
}

/// A single bandwidth measurement point.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BandwidthSample {
    /// Unix timestamp (seconds) when the sample was recorded.
    pub sampled_at: i64,
    /// Upload bytes transferred during `period_secs`.
    pub up_bytes: u64,
    /// Download bytes transferred during `period_secs`.
    pub down_bytes: u64,
    /// Duration of the measurement window (seconds).
    pub period_secs: u32,
}

/// A save of one file that is staged on this computer and waiting for its upload: the held write's queued op and the
/// staged copy it carries ([`StateDb::staged_save_source`]). A `{:?}` prints numbers, never the copy's place or the
/// op's metadata.
#[derive(Clone, PartialEq, Eq)]
pub struct StagedSaveSource {
    /// The queued op that sends it.
    pub op_id: String,
    /// The write the file holds (`files.held_write_id`): the op carries the same id.
    pub write_id: String,
    /// The version the op is sent over now (0: none, a create's): see [`StateDb::staged_save_source`].
    pub base: i64,
    /// The held write's `b`, the base its token names (-1 when none was recorded): the token is
    /// `{token_base}:w{write_id}`.
    pub token_base: i64,
    /// Where the staged copy is.
    pub payload_path: String,
    /// The op's attempts are used up: nothing sends it until the person settles it.
    pub parked: bool,
    /// Unix seconds the save was queued.
    pub queued_at: i64,
    /// The op's metadata, as it was queued with (the staged copy's length, whether it is sealed): what the reader of
    /// the staged copy checks it against.
    pub metadata: Option<serde_json::Value>,
    /// The version the file's row holds now.
    pub current_version: i64,
}

impl std::fmt::Debug for StagedSaveSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedSaveSource")
            .field("base", &self.base)
            .field("token_base", &self.token_base)
            .field("parked", &self.parked)
            .field("queued_at", &self.queued_at)
            .field("current_version", &self.current_version)
            .finish_non_exhaustive()
    }
}
