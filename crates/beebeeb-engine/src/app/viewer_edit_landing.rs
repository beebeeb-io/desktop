//! What became of a viewer save's own queued upload, one look at the local state (w26, v5 bug 8). A save answers
//! "saved" only for a landing the server confirmed; a save the server refused as stale (409 on the upload's init: the
//! file moved on while the person edited) is a conflict the person decides, never "saved".
//!
//! BLOCKS: the state database. Must not: log a name, a path or a byte.

use std::path::Path;

use super::{QueuedSave, landed_version};
use crate::state_db::StateDb;

/// The class a stale-base park carries (`ParkReason::StaleBase`).
const STALE_BASE: &str = "stale_base";

/// How long a save waits for its upload to land (and clear an older link failure) before an older failure counts.
pub(super) const LINK_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);

/// w29: can this save's upload not start? `failure`: the link monitor's latest failure since its last good answer;
/// `since`: unix seconds when the save began; `waited`: how long it has waited. A failure noted since the save began is
/// its own try failing. An older one stays until some request gets an answer: the queued op may be backing off (no new
/// request), so after [`LINK_GRACE`] without a landing it counts too. The save then ends as "stored here, sent later"
/// instead of waiting out the land wait (the Windows test machine run 11: 20 s of "saving" offline). No failure: wait for the upload.
pub(super) fn link_down_since(
    failure: Option<(crate::link_health::LinkFailure, i64)>,
    since: i64,
    waited: std::time::Duration,
) -> bool {
    failure.is_some_and(|(_, at)| at >= since || waited >= LINK_GRACE)
}

/// One look at `queued`'s fate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fate {
    /// The upload landed as this version (the one its own write recorded).
    Landed(i64),
    /// The server's version moved past the base: nothing is sent and the person decides. `theirs`: the version the file
    /// is at now. The save is out of the queue ([`Refused::Retire`]) or parked in it ([`Refused::Keep`]).
    Conflict { theirs: i64 },
    /// The save will not be sent by itself (its tries are used up for another reason): not saved.
    Failed,
    /// Parked on a stale base, but this PC has not yet seen the newer version (the pull brings it): not saved yet.
    ParkedStale,
    /// The op left the queue and no landing is recorded for this save's write.
    Gone,
    /// Still queued or in flight.
    Waiting,
}

/// What a look does with a save the server refused as stale once the newer version is known here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// The window that saved is waiting for this very answer and holds the text as not saved: the refused save leaves
    /// the queue (the same transaction as Keep the other: the op, its session row and the file's held write go), so a
    /// Keep mine that follows queues behind nothing.
    Retire,
    /// Nobody may be waiting (the background watch): the save stays parked with its staged copy. It is retired only
    /// by what replaces it, in that write's own transaction (the person's answer, `state_db/superseded.rs`).
    Keep,
}

/// The fate of `queued`, saved from `base`, with the refused save retired ([`Refused::Retire`]).
#[cfg(test)]
pub(super) fn look(db: &StateDb, file_id: &str, queued: &QueuedSave, base: i64) -> Result<Fate, rusqlite::Error> {
    look_as(db, file_id, queued, base, Refused::Retire)
}

/// The fate of `queued`, saved from `base`; `refused` says what becomes of a save refused as stale.
fn look_as(
    db: &StateDb,
    file_id: &str,
    queued: &QueuedSave,
    base: i64,
    refused: Refused,
) -> Result<Fate, rusqlite::Error> {
    if let Some(version) = landed_version(db, file_id, queued).filter(|version| *version > base) {
        return Ok(Fate::Landed(version));
    }
    let Some(op) = db.get_operation(&queued.op_id)? else {
        return Ok(Fate::Gone);
    };
    if op.attempts < op.max_attempts {
        return Ok(Fate::Waiting);
    }
    if op.last_error.as_deref() != Some(STALE_BASE) {
        return Ok(Fate::Failed);
    }
    let theirs = db.get_file_contract_state(file_id)?.map_or(0, |contract| contract.current_version);
    if theirs <= base {
        return Ok(Fate::ParkedStale);
    }
    if refused == Refused::Keep {
        return Ok(Fate::Conflict { theirs });
    }
    match db.drop_parked(&queued.op_id, theirs)? {
        Some(released) => {
            if let Some(path) = released {
                crate::staged_payload::remove_or_log(db, Path::new(&path));
            }
            Ok(Fate::Conflict { theirs })
        }
        // Not settleable now (a later op of the file, a folder on the move): the save was refused and is still parked,
        // never "saved".
        None => Ok(Fate::ParkedStale),
    }
}

/// `look`, once the server itself has named the file's head (`head`: its version and size, asked at once after a
/// stale-base refusal; this PC's pull would only learn it at its next tick, 30 s). A head past `base` that this PC has
/// not seen is taken in the way a snapshot's newer version is (only the version moves, the queued write keeps its own
/// size), so the refused save is settled in this very look: the person is asked now, and Keep mine saves from the head.
pub(super) fn look_with_head(
    db: &StateDb,
    file_id: &str,
    queued: &QueuedSave,
    base: i64,
    head: Option<(i64, i64)>,
    refused: Refused,
) -> Result<Fate, rusqlite::Error> {
    let fate = look_as(db, file_id, queued, base, refused)?;
    let (Fate::ParkedStale, Some((version, size))) = (fate, head) else {
        return Ok(fate);
    };
    if version <= base {
        return Ok(fate);
    }
    db.apply_snapshot_version(file_id, version, size, false)?;
    look_as(db, file_id, queued, base, refused)
}
