//! 0.9.4: which failures of a queued change waiting cures, for the changes the sync folder and the Files window queue
//! (a File Provider write has its own rule, [`finder_write_failure_is_transient`]).
//!
//! - The network, a server error (5xx, 408, 425, 429) and a busy or locked database: tried again on the normal backoff,
//!   and it never uses up a try.
//! - The account cannot take the change now (a full plan, 507, a billing or a limit refusal; a 413 only when its code
//!   says so, any other is about the upload itself): the person cures it outside this app, so it is tried again with a wait that grows to an hour, never paused and never given up.
//! - Everything else keeps its rule: a session that ended pauses until the sign-in, a refusal of permission pauses, any
//!   other answer uses up a try.
//!
//! [`RefusalBrake`] keeps a full account cheap: thousands of refused uploads would each ask again, and be refused.

use super::*;
use crate::api_client::{AccountRefused, DesktopApiError, InitConflict, UploadRefusalCode, UploadRefused};
use crate::state_db::{WAITS_FOR_ACCOUNT, WAITS_FOR_SPACE};
use std::time::{Duration, Instant};

/// The longest wait between two tries of a change the account cannot take now.
const LONGEST_WAIT_SECS: i64 = 3_600;
/// The attempt at which [`refused_wait_seconds`] reaches [`LONGEST_WAIT_SECS`].
const LONGEST_WAIT_ATTEMPTS: i64 = 8;

/// The changes this rule is for. Never a restore of a version (each one the server took makes a new version, so an
/// answer that was lost must not be asked for without end), and never a download.
fn is_a_change(kind: &OperationKind) -> bool {
    matches!(
        kind,
        OperationKind::UploadVersion
            | OperationKind::UploadFile
            | OperationKind::CreateFolder
            | OperationKind::RenameFile
            | OperationKind::MoveFile
            | OperationKind::TrashFile
            | OperationKind::RestoreFile
    )
}

/// The state of a failed attempt that waiting cures; `None`: the class alone decides, as before.
pub(super) fn waiting_cures(
    op: &PendingOperation,
    class: OperationFailureClass,
    error: &anyhow::Error,
) -> Option<AttemptState> {
    if class == OperationFailureClass::Auth {
        return None;
    }
    if is_a_change(&op.kind) && account_refusal(class, error).is_some() {
        return Some(AttemptState::AccountRefused);
    }
    // A busy database is this PC's own, whatever the change is.
    let busy = class == OperationFailureClass::Locked || error_category(error.as_ref()) == "database_busy";
    (busy || (is_a_change(&op.kind) && is_out_of_reach(error))).then_some(AttemptState::Unreachable)
}

/// No answer of the server, one that did not arrive whole, or one that says it cannot answer now.
fn is_out_of_reach(error: &anyhow::Error) -> bool {
    finder_write_failure_is_transient(OperationFailureClass::Retryable, error)
        || (error_http_status(error).is_none()
            && error.chain().any(|cause| {
                cause
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(|request| !request.is_builder())
            }))
}

/// Why the account cannot take a change now, as the queue's row keeps it ([`WAITS_FOR_SPACE`], [`WAITS_FOR_ACCOUNT`]).
fn account_refusal(class: OperationFailureClass, error: &anyhow::Error) -> Option<&'static str> {
    if let Some(code) = refusal_code(error) {
        return Some(match code {
            UploadRefusalCode::QuotaExceeded | UploadRefusalCode::ObjectBudgetExceeded => WAITS_FOR_SPACE,
            _ => WAITS_FOR_ACCOUNT,
        });
    }
    match error_http_status(error) {
        Some(507) => Some(WAITS_FOR_SPACE),
        Some(402) => Some(WAITS_FOR_ACCOUNT),
        _ => (class == OperationFailureClass::Quota).then_some(WAITS_FOR_SPACE),
    }
}

/// The server's code of a refusal the person cures, wherever the request that met it keeps it.
pub(super) fn refusal_code(error: &anyhow::Error) -> Option<UploadRefusalCode> {
    error.chain().find_map(|cause| {
        if let Some(refused) = cause.downcast_ref::<AccountRefused>() {
            return Some(refused.code);
        }
        if let Some(refused) = cause.downcast_ref::<UploadRefused>() {
            return refused.code;
        }
        if let Some(conflict) = cause.downcast_ref::<InitConflict>() {
            return conflict.refusal;
        }
        match cause.downcast_ref::<DesktopApiError>() {
            Some(DesktopApiError::HttpStatus { snippet, .. }) => serde_json::from_str::<serde_json::Value>(snippet)
                .ok()
                .and_then(|body| UploadRefusalCode::from_code(body["error"].as_str()?)),
            _ => None,
        }
    })
}

/// What the queue's row keeps of a failed attempt: the fixed word of an account's refusal, which "Not sent" groups by,
/// else `text`.
pub(super) fn kept_reason(
    stage: AttemptState,
    class: OperationFailureClass,
    error: &anyhow::Error,
    text: String,
) -> String {
    match account_refusal(class, error) {
        // A File Provider write waits by its own rule, and says why with the same word.
        Some(word) if matches!(stage, AttemptState::AccountRefused | AttemptState::FinderWriteTransient) => {
            word.to_string()
        }
        _ => text,
    }
}

/// The attempt count a refusal by the account records: one more, up to where the wait stops growing, never the last.
pub(super) fn refused_attempt_count(attempts: i64, max_attempts: i64) -> i64 {
    let limit = LONGEST_WAIT_ATTEMPTS.min(max_attempts.saturating_sub(1));
    if attempts >= limit { attempts } else { attempts.saturating_add(1) }
}

/// The wait before the next try, for the count an attempt moved from `before` to `attempts`.
pub(super) fn wait_seconds(count: AttemptCount, before: i64, attempts: i64) -> i64 {
    if count == AttemptCount::UpToTheLongestWait {
        refused_wait_seconds(before, attempts)
    } else {
        retry_delay_seconds(attempts)
    }
}

/// 30 seconds, doubling, up to an hour. A count that does not move any more has reached its limit: the whole hour.
fn refused_wait_seconds(before: i64, attempts: i64) -> i64 {
    if attempts <= before || attempts >= LONGEST_WAIT_ATTEMPTS {
        return LONGEST_WAIT_SECS;
    }
    let doublings = u32::try_from(attempts.max(1) - 1).unwrap_or(0);
    30_i64.saturating_mul(2_i64.saturating_pow(doublings)).min(LONGEST_WAIT_SECS)
}

/// How many uploads and new folders the account may refuse before the refused ones stop asking for a moment.
const REFUSALS_IN_A_ROW: u32 = 8;
const REFUSED_PAUSE: Duration = Duration::from_secs(60);
/// How long one queue step goes on asking for changes that were never sent while the brake is on.
pub(super) const ASKING_PER_STEP: Duration = Duration::from_secs(20);

/// After [`REFUSALS_IN_A_ROW`] refusals by the account with nothing taken in between, no upload or new folder that failed
/// before is sent again for [`REFUSED_PAUSE`]. One never tried still asks once, over as many queue steps as it takes
/// ([`ASKING_PER_STEP`] in each), so a small file that still fits is not held behind large ones.
/// A trash, a rename and a move are always sent: a trash is what frees space. In memory only.
#[derive(Debug, Default)]
pub(super) struct RefusalBrake(std::sync::Mutex<(u32, Option<Instant>)>);

impl RefusalBrake {
    fn is_for(kind: &OperationKind) -> bool {
        matches!(
            kind,
            OperationKind::UploadVersion | OperationKind::UploadFile | OperationKind::CreateFolder
        )
    }

    fn state(&self) -> std::sync::MutexGuard<'_, (u32, Option<Instant>)> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether a change of `kind` that failed before waits now. It stays due, and no try is counted.
    pub(super) fn holds(&self, kind: &OperationKind) -> bool {
        Self::is_for(kind) && self.state().1.is_some_and(|until| Instant::now() < until)
    }

    pub(super) fn refused(&self, kind: &OperationKind) {
        if !Self::is_for(kind) {
            return;
        }
        let mut state = self.state();
        state.0 += 1;
        if state.0 >= REFUSALS_IN_A_ROW {
            *state = (0, Some(Instant::now() + REFUSED_PAUSE));
        }
    }

    /// The account took one: it takes the others too.
    pub(super) fn landed(&self, kind: &OperationKind) {
        if Self::is_for(kind) {
            *self.state() = (0, None);
        }
    }
}
