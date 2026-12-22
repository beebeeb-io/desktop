//! 0.9.3: queued changes whose folder is in the Trash. The server refuses every write into it, so such a change is not
//! sent: it stops, and goes up once its folder is right (a new folder of that name, or the old one restored).

use super::*;

/// Whether this build stops and repairs such changes: Windows. Elsewhere the queue keeps its rules.
pub(super) const STOPS_UNDER_A_TRASHED_FOLDER: bool = cfg!(any(target_os = "windows", test));

/// A change that is not sent: the state DB says that its folder is in the Trash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FolderInTrash;

impl std::fmt::Display for FolderInTrash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::state_db::STOPPED_PARENT_TRASHED)
    }
}

impl std::error::Error for FolderInTrash {}

/// What one repair did. Counts only.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StrandedOps {
    /// Changes given the live folder of that name.
    pub rehomed: usize,
    /// Changes whose folder was restored, due again.
    pub rearmed: usize,
    /// Moves into the trashed folder that the server never had: the item is back at its old place.
    pub moved_back: usize,
}

impl EngineBridge {
    pub async fn repair_ops_under_trashed(&self, _sync_root: &Path, _now: i64) -> Result<StrandedOps, EngineError> {
        Ok(StrandedOps::default())
    }
}
