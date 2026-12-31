//! `working_set_signal` items split out of `runner.rs`.

use super::*;

/// Pure decision core for the materialized-set signal filter (task 1697,
/// audit P0 item 4): a batch is worth a working-set signal when at least one
/// changed item's old-or-new parent is in the materialized set, or when the
/// materialized set is unknown/empty — Apple's documented fallback ("if the
/// extension doesn't keep track of the materialized set… the working set is
/// the entire dataset"), which fails OPEN so changes can never be lost to a
/// missing filter.
///
/// `changed_parent_ids`: the parent folder id of each changed item (None =
/// no parent known). `None` parents always signal: what is at the top level,
/// what is directly in "Shared with me" (that folder has no row), and deletes
/// whose row is gone. The top level is always materialized: it is presented
/// without ever entering the system's materialized-set enumeration.
#[cfg(any(target_os = "macos", any(test, feature = "test-support")))]
// Only the macOS build calls this outside tests; other targets build it for the tests.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn working_set_signal_needed(changed_parent_ids: &[Option<String>], materialized: &[String]) -> bool {
    if materialized.is_empty() {
        return !changed_parent_ids.is_empty();
    }
    let materialized: std::collections::HashSet<&str> = materialized.iter().map(String::as_str).collect();
    changed_parent_ids.iter().any(|parent| match parent {
        None => true,
        Some(parent_id) => {
            parent_id == "__fp_root__"
                || parent_id == "NSFileProviderRootContainerItemIdentifier"
                || parent_id == "rootContainer"
                // Task 1698: the trash container is a SYSTEM container —
                // always materialized, symmetric with the Swift
                // WorkingSetStore.alwaysMaterializedIdentifiers().
                || parent_id == "NSFileProviderTrashContainerItemIdentifier"
                || parent_id == "trashContainer"
                || materialized.contains(parent_id.as_str())
        }
    })
}

/// Task 1697: the daemon's ONLY replica-refresh channel. Under
/// `NSFileProviderReplicatedExtension` the system honors signals for the
/// WORKING SET alone (`.rootContainer` is ignored by design); the extension's
/// enumerator then pulls the daemon's change log via `ListChanges`. This
/// replaces the dead `file-provider-invalidate` Tauri event (zero consumers)
/// with a real signal through the ObjC FFI bridge. macOS-only and
/// best-effort: a failed signal is logged and never fails the tick.
///
/// Returns `true` when the signal was DROPPED because the shared bridge gate was busy (Task 9 fix round 1,
/// item B), or when macOS gave no answer to it in time: the caller owes those ids to the next tick
/// (`OwedWorkingSetSignal`), because nothing else re-sends them.
#[cfg(target_os = "macos")]
pub(super) fn signal_file_provider_working_set(db: &StateDb, reason: &str, item_ids: &[String]) -> bool {
    if !crate::file_provider_port::should_signal_working_set(item_ids) {
        return false;
    }
    // Audit P0 item 4: filter the signal to changes whose old-or-new parent
    // is materialized (the set the extension publishes via ReportMaterialized).
    // Fail-open on empty/unknown (see working_set_signal_needed).
    // Fix-all 2, item 12: BOTH ends of a move. Only the parent the row has NOW was read here, so a move into a folder
    // Finder never listed was skipped, and the folder it left kept showing the item until that other folder was
    // opened (an in-app Move reached Finder 29 minutes later). The folders the log says a move left are read too.
    // A full listing's worth of ids is not looked up one by one (each reads the change log from its start): it signals,
    // as an unknown parent does.
    let parents: Vec<Option<String>> = if item_ids.len() > OWED_SIGNAL_MAX_IDS {
        vec![None]
    } else {
        db.fp_signal_parents(item_ids, 0).unwrap_or_else(|_| vec![None])
    };
    let materialized = db.materialized_containers().unwrap_or_default();
    if !working_set_signal_needed(&parents, &materialized) {
        tracing::debug!(
            reason,
            items = item_ids.len(),
            "no materialized parent changed; skipping the working-set signal"
        );
        return false;
    }
    // Through the one bridge gate, like every other File Provider call: a busy
    // gate fails at once, and the signal is reported as dropped so the caller can owe it to the next tick.
    let mut dropped = false;
    #[cfg(any(test, feature = "test-support"))]
    SIGNALS_ASKED.with(|asked| asked.set(asked.get() + 1));
    match crate::file_provider_port::signal_working_set() {
        Ok(outcome) => {
            tracing::debug!(
                reason,
                items = item_ids.len(),
                ?outcome,
                "signaled the File Provider working set"
            );
            tell_the_folders(item_ids.len(), &parents, &materialized);
        }
        Err(e) if crate::file_provider_port::is_gate_busy(&e) => {
            dropped = true;
            tracing::warn!(
                reason,
                "the working-set signal met a busy bridge gate; it is owed to the next tick"
            );
        }
        Err(e) => {
            // The system gave no answer in time, so nobody knows whether it heard: owed, as after a busy gate. What it
            // refuses is not asked again: it would be refused every few seconds.
            use crate::finder_setup::error::{BRIDGE_DOMAIN, bridge_code};
            dropped = e.domain == BRIDGE_DOMAIN && e.code == bridge_code::SIGNAL_TIMEOUT;
            // `redacted()`: the OS message can name a file or a folder, and `tracing` is a file now.
            tracing::warn!(reason, error = %e.redacted(), "signaling the File Provider working set failed (best-effort)");
        }
    }
    // Best-effort log hygiene. Lines older than a week that Finder read go. NEVER touches the replica's cursor.
    if let Err(e) = db.sweep_file_changes(now_secs() - 7 * 24 * 3600) {
        tracing::debug!(error = %e, "change-log sweep failed (best-effort)");
    }
    dropped
}

/// A tick's signal of a few changes also names the folders they touched, one by one beside the working set (fix-all 2,
/// item 12: an in-app edit does, and a move made on another device takes the same path): only folders Finder holds (the
/// top, the trash, the materialized ones), best effort, and from the thread that tells Finder (never this loop). A big
/// batch is the working set's alone.
#[cfg(target_os = "macos")]
fn tell_the_folders(items: usize, parents: &[Option<String>], materialized: &[String]) {
    use crate::file_provider_port::{Container, FinderTell, tell_finder};
    /// The most items a tick's signal names folders for.
    const MOST_ITEMS: usize = 64;
    if items > MOST_ITEMS {
        return;
    }
    let mut containers: Vec<Container> = Vec::new();
    for parent in parents {
        let container = Container::of_parent(parent.as_deref());
        let held = match &container {
            Container::Top | Container::Trash => true,
            Container::Folder(id) => materialized.is_empty() || materialized.contains(id),
        };
        if held && !containers.contains(&container) {
            containers.push(container);
        }
    }
    if !containers.is_empty() {
        tell_finder(FinderTell {
            working_set: false,
            ids: Vec::new(),
            containers,
        });
    }
}

/// Non-macOS stub: Windows CFAPI refreshes placeholders natively and Linux
/// FUSE is an unmounted prototype.
#[cfg(not(target_os = "macos"))]
pub(super) fn signal_file_provider_working_set(db: &StateDb, reason: &str, item_ids: &[String]) -> bool {
    let _ = (db, reason, item_ids);
    false
}

/// The most ids a dropped signal's debt keeps. A gate that stays busy for hours must not make the debt
/// grow without bound.
pub(super) const OWED_SIGNAL_MAX_IDS: usize = 2000;

/// What the debt becomes past the cap: one id no row has. `working_set_signal_needed` treats the
/// unknown parent as a change that always signals, so the signal still goes out, unfiltered.
pub(crate) const OWED_SIGNAL_UNKNOWN_ID: &str = "__owed-working-set-signal__";

/// Working-set signals that met a busy bridge gate and are owed to the next tick (Task 9 fix round 1,
/// item B). The signal is the daemon's ONLY replica-refresh channel; the gate never queues, so a signal
/// that finds it busy (a reconciler `addDomain`, a window-focus read, the startup sweep) is dropped, and
/// before this nothing re-sent it: on a quiet account Finder stayed stale until some later tick happened
/// to change a materialized parent. Now the dropped ids are added to the next tick's signal, so the
/// staleness is at most one tick (`TICK_INTERVAL`, 30 s).
#[derive(Debug, Default)]
pub(super) struct OwedWorkingSetSignal {
    pub(super) ids: Vec<String>,
}

/// Task 2190: working-set signals a command could not deliver (a decision on a parked conflict met a
/// busy bridge gate, or the signal failed). The next tick takes them into its debt
/// ([`OwedWorkingSetSignal::take_command_debt`]), so they are re-sent with its signal, and stay owed
/// while the gate is busy, by the same rule as the tick's own.
pub(super) static COMMAND_OWED_SIGNAL: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Task 2190: owe `ids` to the next tick's working-set signal.
#[cfg(any(target_os = "macos", any(test, feature = "test-support")))]
pub fn owe_working_set_signal(ids: &[String]) {
    let mut owed = COMMAND_OWED_SIGNAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let merged = first_seen(&owed, ids);
    *owed = merged;
}

/// The ids of `first`, then those of `then`, each once, in the order they were first seen. A full listing puts every
/// id of the library through here, so it looks an id up in a set: comparing each with all before it held the tick at
/// a full core for more than ten minutes on 340,000 items.
fn first_seen(first: &[String], then: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::with_capacity(first.len() + then.len());
    first
        .iter()
        .chain(then)
        .filter(|id| seen.insert(id.as_str()))
        .cloned()
        .collect()
}

impl OwedWorkingSetSignal {
    /// Task 2190: the commands' undelivered signals join this debt (once: the queue is emptied).
    pub(super) fn take_command_debt(&mut self) {
        let taken = std::mem::take(
            &mut *COMMAND_OWED_SIGNAL
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        if !taken.is_empty() {
            let merged = self.merged_with(&taken);
            self.record(true, merged);
        }
    }

    /// A debt that opens with `ids`: changes recorded before the tick loop started, which the first
    /// tick's signal must carry. Bounded like any other debt.
    pub(super) fn owing(ids: Vec<String>) -> Self {
        let mut owed = Self::default();
        owed.record(!ids.is_empty(), ids);
        owed
    }

    /// What this tick should signal: the debt, then this tick's ids, first-seen order, no duplicates. Not
    /// empty whenever something is owed, which keeps `should_signal_working_set` from skipping a quiet tick.
    pub(super) fn merged_with(&self, ids: &[String]) -> Vec<String> {
        first_seen(&self.ids, ids)
    }

    /// Something is owed to the next signal.
    pub(super) fn is_owing(&self) -> bool {
        !self.ids.is_empty()
    }

    /// After a signal attempt for `sent` (what `merged_with` returned): a drop makes it the new debt,
    /// anything else pays the debt.
    pub(super) fn record(&mut self, dropped: bool, sent: Vec<String>) {
        if !dropped {
            self.ids.clear();
        } else if sent.len() > OWED_SIGNAL_MAX_IDS {
            self.ids = vec![OWED_SIGNAL_UNKNOWN_ID.to_string()];
        } else {
            self.ids = sent;
        }
    }
}

/// Task 1697 review fix (T3): ONE working-set signal per tick. Merges the
/// local operation queue's invalidations with the remote ingestion's applied
/// ids (server-side creates/modifies/moves/deletes reached state.db without
/// any signal before) into a single id list, and picks the reason from
/// whichever sides contributed — a mixed tick signals ONCE, not twice. An
/// all-empty tick keeps today's shape: an `operations_applied` call with an
/// empty batch (the signal path no-ops on it but still runs its log sweep).
pub(super) fn tick_working_set_signal(
    local_invalidated: &[String],
    remote_applied: &[String],
) -> (&'static str, Vec<String>) {
    if local_invalidated.is_empty() && remote_applied.is_empty() {
        return ("operations_applied", Vec::new());
    }
    let ids = first_seen(local_invalidated, remote_applied);
    let reason = match (local_invalidated.is_empty(), remote_applied.is_empty()) {
        (false, false) => "operations_applied+remote_changes_applied",
        (false, true) => "operations_applied",
        (true, false) => "remote_changes_applied",
        (true, true) => unreachable!("handled above"),
    };
    (reason, ids)
}
