//! A file that is only partly on this PC (Windows): which version its bytes are of, what may still be put into it,
//! and what becomes of a change made in it. The rules, free of the platform; `windows_cf::fill_guard` reads the
//! placeholder and asks them.
//!
//! - Bytes of one version are never joined by another version's ([`bytes_on_disk`]).
//! - Bytes on disk are never written over ([`gaps`]): a program can write to a part that arrived while the rest is
//!   still coming.
//! - A change in a file that is not whole cannot be sent (its other bytes are not here), and nothing may be fetched
//!   over it: it is held, in the list of held edits ([`hold`]), and the bytes stay. A file that only the engine marked
//!   as changed holds none (`fill_guard::marked_by_the_engine`): it is emptied, and opens again.

use super::*;

/// Why a change in a file that is only partly on disk is held (a `held_edits` reason).
pub(super) const HELD_PARTLY_ON_DISK: &str = "partly_on_disk";

/// The version one download serves, read from its metadata before a byte of it is transferred.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServedVersion {
    /// The pinned version's id; `None` for a legacy file.
    pub object_version_id: Option<String>,
    /// Its number (for a legacy file the row's, read before the download).
    pub number: Option<i64>,
}

impl ServedVersion {
    pub(super) fn from_metadata(
        meta: &serde_json::Value,
        pin: Option<&crate::download_pin::PinnedVersion>,
        legacy_version: Option<i64>,
    ) -> Self {
        Self {
            object_version_id: pin.map(|pin| pin.object_version_id.to_string()),
            number: meta["download_version"]["version_number"].as_i64().or(legacy_version),
        }
    }
}

/// Asked once the version a download serves is known, before any of it is transferred. An error ends the download.
pub type BeforeFill<'a> = &'a (dyn Fn(&ServedVersion) -> anyhow::Result<()> + Sync);

/// A fetch that was not made, or was stopped, to keep the bytes on disk. The word is a fixed one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FillRefused(pub &'static str);

impl std::fmt::Display for FillRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "fetch refused, the bytes on disk are kept: {}", self.0)
    }
}

impl std::error::Error for FillRefused {}

/// Whether the bytes on disk are of the version about to be served.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BytesOnDisk {
    Same,
    Different,
    /// The row cannot say (a legacy row, or bytes of more than one version).
    Unknown,
}

/// The version ids decide when both are known; else the version numbers; else nothing is known.
pub fn bytes_on_disk(filled: &crate::state_db::FilledVersion, served: &ServedVersion) -> BytesOnDisk {
    let answer = |same: bool| if same { BytesOnDisk::Same } else { BytesOnDisk::Different };
    let minted = filled.minted_object_version_id.as_deref();
    if minted == Some(crate::state_db::STALE_RANGES) {
        return BytesOnDisk::Different;
    }
    if let (Some(minted), Some(served)) = (minted, served.object_version_id.as_deref()) {
        return answer(minted == served);
    }
    let held = match &filled.candidate {
        Some((version, Some(_))) => Some(*version),
        Some((_, None)) => None,
        None => filled.agreed_version,
    };
    match (held, served.number.filter(|number| *number > 0)) {
        (Some(held), Some(number)) => answer(held == number),
        _ => BytesOnDisk::Unknown,
    }
}

/// The page every Cloud Files transfer starts on, and ends on unless it ends at the end of the file.
const PAGE: u64 = 4096;

/// The parts of `[start, end)` that are not in `on_disk` (`(offset, length)`, in any order), each on page boundaries
/// or at `size`. `None`: a part that is missing shares its page with bytes on disk, so it cannot be sent without
/// writing over them.
pub fn gaps(start: u64, end: u64, size: u64, on_disk: &[(u64, u64)]) -> Option<Vec<(u64, u64)>> {
    let mut held: Vec<(u64, u64)> = on_disk
        .iter()
        .map(|(offset, length)| ((*offset).max(start), offset.saturating_add(*length).min(end)))
        .filter(|(from, to)| from < to)
        .collect();
    held.sort_unstable();
    held.push((end, end));
    let (mut at, mut out) = (start, Vec::new());
    for (from, to) in held {
        if from > at {
            if at % PAGE != 0 || (from % PAGE != 0 && from != size) {
                return None;
            }
            out.push((at, from - at));
        }
        at = at.max(to);
    }
    Some(out)
}

/// Hold the change in `file_id`'s partly downloaded file: shown with the other held edits, its bytes left as they
/// are. `unknown`: nobody can say whether the bytes were changed (a file of unknown content, marked not in sync by the
/// start-up guard). `fingerprint` names the content held, so the same one is recorded once.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn hold(db: &StateDb, file_id: &str, fingerprint: &str, unknown: bool) {
    let reason = if unknown { HELD_CONTENT_UNKNOWN } else { HELD_PARTLY_ON_DISK };
    match db.hold_unsent_edit(file_id, reason, fingerprint, now_secs()) {
        Ok(true) => {
            tracing::info!(file_id = %file_id, unknown, "a file that is only partly on disk holds a change; its bytes are kept, not sent")
        }
        Ok(false) => {}
        Err(e) => tracing::warn!(file_id = %file_id, error = %e, "sync folder: could not record a held edit"),
    }
}

/// `classify_tracked_edit`'s answer for a row that is not `Local`. One that is downloading is asked again at every
/// pass (by path, no byte read): a save made while it downloads is judged once the download has settled. In error, only
/// one the next tick can settle is ([`settles_soon`]): a later write to any other is named by the change feed.
pub(super) fn judge_unsettled(bridge: &EngineBridge, path: &Path, row: &FileEntry) -> LocalPathVerdict {
    if row.is_dir() {
        return LocalPathVerdict::Settled;
    }
    match row.status {
        FileStatus::Downloading => LocalPathVerdict::Skip,
        FileStatus::Error => {
            hold_if_edited(bridge, path, &row.file_id);
            if settles_soon(bridge, path, &row.file_id) {
                LocalPathVerdict::Skip
            } else {
                LocalPathVerdict::Settled
            }
        }
        // A download that was cut off leaves its record and part of the file, and a file of unknown content may be partly
        // here; any other online-only file holds nothing.
        FileStatus::CloudOnly if matches!(bridge.db.may_hold_fetched_bytes(&row.file_id), Ok(true)) => {
            hold_if_edited(bridge, path, &row.file_id);
            LocalPathVerdict::Settled
        }
        _ => LocalPathVerdict::Settled,
    }
}

/// Whether a row in error is still settled without a new write: a fetch of it runs, or [`settle_whole_after_failure`]
/// makes it `Local`, or the poison sweep has yet to judge it. Not one whose upload failed: its operation stays queued.
fn settles_soon(bridge: &EngineBridge, path: &Path, file_id: &str) -> bool {
    #[cfg(target_os = "windows")]
    return fetch_in_flight(file_id)
        || match bridge.db.poison(file_id) {
            Ok(Some(row)) => !row.needs_attention,
            Ok(None) => {
                crate::windows_cf::placeholders::fully_on_disk(path)
                    && !bridge.db.sync_folder_upload_queued(file_id).unwrap_or(false)
            }
            Err(_) => true,
        };
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (bridge, path, file_id);
        false
    }
}

/// A change in a partly downloaded file no fetch is filling is held (Windows; elsewhere no file is partly on disk).
/// Not in one the poison sweep will empty: the engine itself marked it not in sync.
pub(super) fn hold_if_edited(bridge: &EngineBridge, path: &Path, file_id: &str) {
    #[cfg(target_os = "windows")]
    if !fetch_in_flight(file_id)
        && !matches!(bridge.db.poison(file_id), Ok(Some(row)) if !row.needs_attention)
    {
        crate::windows_cf::fill_guard::hold_if_edited(&bridge.db, path, file_id);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (bridge, path, file_id);
}

#[cfg(target_os = "windows")]
fn fetch_in_flight(file_id: &str) -> bool {
    FETCHES_IN_FLIGHT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(file_id)
}

/// Beside `syncflow::settle_ended_downloads`: a file whose download failed or was refused, and that is whole on disk
/// now (a program wrote all of it), is `Local` again, so its content is compared and a change is sent.
#[cfg(target_os = "windows")]
pub(super) fn settle_whole_after_failure(bridge: &EngineBridge, sync_root: &Path) {
    let rows = match bridge.db.list_ended_downloads_to_settle() {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "files whose download ended could not be read; the next tick tries again");
            return;
        }
    };
    for (file_id, rel, status, size) in rows {
        let Some(path) = entry_place(&bridge.db, sync_root, &file_id, &rel) else {
            continue;
        };
        if !path.is_file()
            || !crate::windows_cf::placeholders::fully_on_disk(&path)
            || !matches!(names_another(&bridge.db, &path, &file_id), Ok(false))
        {
            continue;
        }
        let changed = {
            // Under the tracker's lock, so no fetch can begin in between.
            let fetches = FETCHES_IN_FLIGHT
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            !fetches.contains_key(&file_id)
                && bridge
                    .db
                    .set_status_if(&file_id, status, FileStatus::Local)
                    .unwrap_or(false)
        };
        if changed {
            tracing::info!(file_id = %file_id, whole = true, "a download that ended unfinished or unrecorded is settled");
            let _ = bridge.db.mark_cached(&file_id, "", size, now_secs());
        }
    }
}
