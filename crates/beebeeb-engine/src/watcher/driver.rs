//! `driver` items split out of `watcher.rs`.

use super::*;

/// An event delivered by a Windows Cloud Files NOTIFY callback. Push-only from
/// the callback side ([`crate::windows_cf::callbacks`]); consumed by
/// [`debounce_loop`].
#[derive(Debug, Clone)]
pub enum NotifyEvent {
    /// A handle that may have written a new/modified file has closed
    /// (`NOTIFY_FILE_CLOSE_COMPLETION`). The create/modify trigger. Debounced
    /// per path, then classified + uploaded if it is a genuinely-new user file.
    CloseCompletion(PathBuf),
    /// A file/dir was deleted (`NOTIFY_DELETE_COMPLETION`). Point-in-time — the
    /// op already happened, so no debounce: dispatched immediately.
    /// `by_this_process`: the engine made it (LD-0113: never put back as a protected change).
    /// `file_id`: the item the placeholder named (0.9.3: a trashed item's leftover can hold a live item's path).
    Delete {
        path: PathBuf,
        file_id: Option<String>,
        by_this_process: bool,
    },
    /// A file/dir was renamed or moved (`NOTIFY_RENAME_COMPLETION`). `source`
    /// is the old absolute path, `target` the new absolute path. Point-in-time,
    /// dispatched immediately.
    Rename {
        source: PathBuf,
        target: PathBuf,
        file_id: Option<String>,
        by_this_process: bool,
    },
    /// 0.9.4: the change journal says that a folder of the account is gone ([`local_folders`]). Not from a callback;
    /// judged once more here, then handled as a `Delete`.
    FolderGone(GoneFolder),
    /// 0.9.6: the folder at `path` is the item `item` again (it was put back). It stands behind the deletes told before it.
    FolderBack { path: PathBuf, item: String },
}

/// Owned handle to the running upload driver. Dropping it signals BOTH the
/// debounce task and the enumeration scan task to exit; once the debounce task
/// exits the registered NOTIFY sender is closed, so the Cloud Files callbacks
/// find no receiver and drop events harmlessly.
pub struct WatcherHandle {
    // Dropping these senders closes their oneshot channels, which ends the
    // debounce loop and the scan loop respectively.
    pub(super) _shutdown_debounce: tokio::sync::oneshot::Sender<()>,
    pub(super) _shutdown_scan: tokio::sync::oneshot::Sender<()>,
}

/// Start the upload driver for `sync_root`: register the NOTIFY-event sender so
/// the Cloud Files callbacks can push create/modify/delete/rename events, and
/// spawn the debounce + classify + enqueue loop.
///
/// Returns `Some(WatcherHandle)`. (It is infallible today — there is no OS
/// watcher to fail — but the `Option` return is kept so the call site in
/// `runner::run` is unchanged and a future fallible setup step can short-circuit
/// to `None`.)
pub fn spawn(bridge: Arc<EngineBridge>, sync_root: PathBuf) -> Option<WatcherHandle> {
    let (event_tx, event_rx) = mpsc::unbounded_channel::<NotifyEvent>();
    let (shutdown_debounce_tx, shutdown_debounce_rx) = tokio::sync::oneshot::channel::<()>();
    let (shutdown_scan_tx, shutdown_scan_rx) = tokio::sync::oneshot::channel::<()>();

    // Hand the sender to the Cloud Files callback layer. The `extern "system"`
    // NOTIFY callbacks can't capture state, so they reach this sender through a
    // OnceLock (set here). Windows-only; a no-op on other platforms.
    #[cfg(target_os = "windows")]
    crate::windows_cf::set_notify_sender(event_tx.clone());

    // Keep `event_tx` alive for the lifetime of the loop on every platform so
    // the channel doesn't close immediately on non-Windows builds (where the
    // sender is never registered). The debounce loop owns the receiver.
    let _keep_tx = event_tx;

    tracing::info!(
        sync_root = %sync_root.display(),
        scan_interval_secs = SCAN_INTERVAL.as_secs(),
        "sync-root upload driver started (CF NOTIFY dispatch + enumeration scan)"
    );

    // Before the first queue step: what was put back while the app was closed is looked at first.
    bridge.trash_hold.scans_run(true);
    tokio::spawn(debounce_loop(
        bridge.clone(),
        sync_root.clone(),
        event_rx,
        shutdown_debounce_rx,
        _keep_tx,
    ));
    tokio::spawn(scan_loop(bridge, sync_root, shutdown_scan_rx));

    Some(WatcherHandle {
        _shutdown_debounce: shutdown_debounce_tx,
        _shutdown_scan: shutdown_scan_tx,
    })
}

/// How long a deleted entry may still be seen at its place.
#[cfg(target_os = "windows")]
const LEAVES_WITHIN: Duration = Duration::from_millis(500);

/// Windows tells of a downloaded file's move into the Recycle Bin a few milliseconds before the file has left its place.
/// Looked at then, the item still has its entry, and its delete would count as none. So this waits until the entry is
/// gone, or something else is there; no longer than [`LEAVES_WITHIN`], for an item that did get its entry back. Later
/// events wait too: they keep their order.
#[cfg(target_os = "windows")]
pub(crate) async fn until_it_left(bridge: &EngineBridge, event: &NotifyEvent) {
    use crate::unknown_check::{EntryIdentity, entry_identity_at};
    let (path, id) = match event {
        NotifyEvent::Delete { path, file_id: Some(id), by_this_process: false } => (path, id),
        NotifyEvent::Rename { source, target, file_id: Some(id), by_this_process: false }
            if super::change_feed::in_recycle_bin(target) =>
        {
            (source, id)
        }
        _ => return,
    };
    let since = Instant::now();
    while since.elapsed() < LEAVES_WITHIN {
        // Read inside the loop: an upload that lands meanwhile changes the row's id.
        let item = item_id_of(bridge.db(), id).ok();
        let still_there = match entry_identity_at(path) {
            EntryIdentity::Names(there) => item.is_some() && item_id_of(bridge.db(), &there).ok() == item,
            EntryIdentity::Unreadable => true,
            EntryIdentity::NotPlaceholder | EntryIdentity::Nameless => false,
        };
        if !still_there {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 0.9.5: `event` takes an entry away from its path: the scan does not handle that delete again when the change journal
/// names it, whatever becomes of the event.
fn note_told(sync_root: &Path, event: &NotifyEvent) {
    let (NotifyEvent::Delete { path, .. } | NotifyEvent::Rename { source: path, .. }) = event else {
        return;
    };
    // Windows can spell the sync folder in another way than the scan does.
    let as_scanned = crate::engine_bridge::relative_db_path(sync_root, path).map(|rel| sync_root.join(rel));
    note_delete_told(as_scanned.as_deref().unwrap_or(path));
}

/// How often [`debounce_loop`] wakes while no file settles and no delete waits. What is left to look at then (the trashes
/// of shared items, suppressions nobody asked for) can wait a second, and ten wakes a second keep a processor from
/// resting. An event is handled when it comes, and sets the pace back to [`DEBOUNCE_TICK`].
const AT_REST: Duration = Duration::from_secs(1);

/// Drain NOTIFY events: debounce close-completions per path and dispatch
/// deletes/renames immediately. Once a close-completion path has settled, run
/// the shared classifier and (if it survives) enqueue an encrypted upload.
pub(super) async fn debounce_loop(
    bridge: Arc<EngineBridge>,
    sync_root: PathBuf,
    mut event_rx: mpsc::UnboundedReceiver<NotifyEvent>,
    mut shutdown_rx: tokio::sync::oneshot::Receiver<()>,
    // Held so the channel stays open for the whole loop lifetime even if no
    // callback sender is registered (non-Windows / pre-callback startup).
    _keep_tx: mpsc::UnboundedSender<NotifyEvent>,
) {
    // path → last time we saw a close-completion for it. We flush a path only
    // once its last event is older than DEBOUNCE (it has stopped changing).
    let mut pending: HashMap<PathBuf, Instant> = HashMap::new();
    let mut look_at = tokio::time::Instant::now() + DEBOUNCE_TICK;
    // 0.9.4: trashes the last run left waiting for more deletes: none come any more.
    trash_hold::release(&bridge, &sync_root, true, true);

    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown_rx => {
                tracing::debug!("sync-root upload driver shutting down");
                break;
            }
            maybe_event = event_rx.recv() => {
                if let Some(event) = &maybe_event {
                    note_told(&sync_root, event);
                }
                #[cfg(target_os = "windows")]
                if let Some(event) = &maybe_event {
                    until_it_left(&bridge, event).await;
                }
                let maybe_event = match maybe_event {
                    Some(event) => match local_folders::as_delete(&bridge, &sync_root, event) {
                        Some(event) => Some(event),
                        None => {
                            look_at = look_at.min(tokio::time::Instant::now() + DEBOUNCE_TICK);
                            continue;
                        }
                    },
                    None => None,
                };
                match maybe_event {
                    // `as_delete` gives none.
                    Some(NotifyEvent::FolderGone(_)) => {}
                    // The deletes told before it that were handled after the scan saw the folder back.
                    Some(NotifyEvent::FolderBack { path, item }) => {
                        if path.is_dir() {
                            bridge.folder_is_back(&sync_root, &path, &item);
                        }
                    }
                    Some(NotifyEvent::CloseCompletion(path)) => {
                        // Debounce: record/refresh the settle timer for this path.
                        pending.insert(path, Instant::now());
                    }
                    Some(NotifyEvent::Delete { path, file_id, by_this_process }) => {
                        // The file is already gone — handle immediately. Drop any
                        // pending close-completion for the same path so a stale
                        // settle doesn't try to upload a now-deleted file.
                        pending.remove(&path);
                        // task 0806: if the ENGINE just removed this placeholder to
                        // reconcile a REMOTE deletion, this NOTIFY is an echo of OUR
                        // own delete — drop it (consuming the suppression entry) so we
                        // never queue a redundant server trash. A genuine user delete
                        // has no entry and falls through to handle_delete as before.
                        if take_engine_delete_suppressed(&path) {
                            tracing::debug!("upload driver: dropping engine-originated delete (remote-deletion reconcile)");
                        } else {
                            let check = ProtectionCheck::unless(by_this_process);
                            let _one = one_delete_at_a_time();
                            bridge.trash_hold.delete_arrived();
                            handle_delete_with(&bridge, &sync_root, &path, file_id.as_deref(), check);
                        }
                    }
                    Some(NotifyEvent::Rename { source, target, file_id, by_this_process }) => {
                        // A rename invalidates a pending close-completion for the
                        // OLD path; the NEW path's close (if any) will arrive on
                        // its own event.
                        pending.remove(&source);
                        let check = ProtectionCheck::unless(by_this_process);
                        handle_rename_with(&bridge, &sync_root, &source, &target, file_id.as_deref(), check).await;
                    }
                    // Sender dropped (handle gone) — exit.
                    None => break,
                }
                look_at = look_at.min(tokio::time::Instant::now() + DEBOUNCE_TICK);
            }
            _ = tokio::time::sleep_until(look_at) => {
                // task 0806: sweep stale engine-delete suppressions so a registered
                // delete whose NOTIFY never arrived can't shadow a later user delete.
                prune_stale_engine_suppressions();
                if bridge.trash_hold.ended() {
                    trash_hold::release(&bridge, &sync_root, false, false);
                }
                if bridge.trash_hold.ended_in_shares() {
                    trash_hold::release(&bridge, &sync_root, true, false);
                }
                let now = Instant::now();
                let ready: Vec<PathBuf> = pending
                    .iter()
                    .filter(|(_, seen)| now.duration_since(**seen) >= DEBOUNCE)
                    .map(|(p, _)| p.clone())
                    .collect();
                for path in ready {
                    pending.remove(&path);
                    // Task 1640 (review P2-5): classifying a tracked file reads and hashes it.
                    let (settle_bridge, settle_root) = (bridge.clone(), sync_root.clone());
                    if let Err(e) =
                        tokio::task::spawn_blocking(move || handle_settled_path(&settle_bridge, &settle_root, &path)).await
                    {
                        tracing::warn!(error = %e, "upload driver: settling a closed file panicked; continuing");
                    }
                }
                let busy = !pending.is_empty() || bridge.trash_hold.is_armed();
                look_at = tokio::time::Instant::now() + if busy { DEBOUNCE_TICK } else { AT_REST };
            }
        }
    }
}
