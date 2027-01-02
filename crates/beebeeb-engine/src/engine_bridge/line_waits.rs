//! Changes that wait for the line. Without a connection each try of a queued change fails, and the wait for the next one
//! grows to a quarter of an hour ([`retry_delay_seconds`]). Once the line is back those changes are due at once.
//!
//! In memory only; a start finds them by the word in their row (`WAITS_FOR_LINE`). Nothing here writes the queue, and the
//! count of their tries stays. Must not: name a change whose last try got an answer, a refusal or a 5xx (its wait is meant).

use super::*;
use crate::link_health::{LinkReason, classify_error};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

/// By op id, the retry time its last try left it. A change whose retry time is another by now was tried again, or was
/// given a wait of its own since: it is not meant any more.
#[derive(Default)]
struct LineWaits {
    waiting: HashMap<String, i64>,
    /// Those that waited when the line came back.
    due: HashMap<String, i64>,
}

static LINE_WAITS: LazyLock<Mutex<LineWaits>> = LazyLock::new(Mutex::default);

fn line_waits() -> MutexGuard<'static, LineWaits> {
    LINE_WAITS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a try that failed with `error` got no answer: no connection, or one that broke off. Not a refusal or a 5xx.
pub(super) fn is_the_line(error: &anyhow::Error) -> bool {
    classify_error(error).is_some_and(|failure| !matches!(failure.reason, LinkReason::Http5xx(_)))
}

/// A try of `op_id` failed with `error`, and the next one is at `next_retry_at`.
pub(super) fn note_failed_try(op_id: &str, error: &anyhow::Error, next_retry_at: i64) {
    if is_the_line(error) {
        line_waits().waiting.insert(op_id.to_string(), next_retry_at);
    }
}

/// The line was gone and is back: every change that waits for it is due. `false`: none does.
pub(crate) fn line_is_back() -> bool {
    let mut waits = line_waits();
    waits.due = std::mem::take(&mut waits.waiting);
    !waits.due.is_empty()
}

/// Whether `op` is due at `at`: by its own time, or because it waited for the line.
pub(super) fn is_due(op: &PendingOperation, at: i64) -> bool {
    op.next_retry_at <= at || line_waits().due.get(&op.op_id) == Some(&op.next_retry_at)
}

/// How far ahead of now a list of the queue has to look for [`is_due`]: 0 while nothing waited for the line.
pub(super) fn look_ahead_secs() -> i64 {
    if line_waits().due.is_empty() { 0 } else { retry_delay_seconds(i64::MAX) }
}
