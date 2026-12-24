//! `telemetry` items split out of `runner.rs`.

use super::*;

// Whether a session is ended (`AuthHealth::expired`, the trigger for the persistent "You're signed out on this device"
// banner and for the sign-in screen) is decided by ONE question, never by a 401 alone: Beebeeb answers 401 for more
// than a deleted session (a locked account at the step-up's first request, a session too old for a confirmation, a
// passphrase it asks for, a confirmation that does not match). A 401 from a feed (an account call, a step-up start, the
// device registration, the heartbeat, the sync tick) only makes the session SUSPECT; `Engine::confirm_suspected_refusal`
// asks `GET /api/v1/auth/me` with the session's CURRENT token: 401 ends the session at once (task
// drive-complete-mac-271), 200 drops the suspicion, no answer (offline, a 5xx) leaves it to be asked again. ANY
// successful call clears both `expired` and the suspicion.

/// Shared, per-account auth-health tracker (task 1546 Codex round 2, finding
/// 5). Fed by BOTH the heartbeat producer's `post_heartbeat` calls and the
/// main tick loop's `sync_tick` calls — whichever one talks to the server
/// next advances or resets the streak. While sync is paused and no heartbeat
/// runs, the paused tick's check of who is signed in feeds it instead (task
/// 2521). The engine's own calls are decided on the HTTP status
/// ([`AuthHealth::note_api_answer`]). Lives on `AccountRuntime` (`Arc`'d,
/// same pattern as `sync_paused`) so `sync_status` can read [`Self::is_expired`]
/// without touching the engine task, and is cloned into [`EngineRunner::spawn`]
/// / [`run`] the same way `sync_paused` already is.
///
/// Task 2535: it also keeps WHEN the engine's own loop last fed it ([`AuthHealth::fed_within`]), for the account's
/// session watch (`app::session_watch`), which checks the session only while nothing else has. A feed counts only
/// when it decided something about the session (an answer cleared the run, or a refusal added one): a tick or a call
/// that failed offline, with a 5xx or without a reason proved nothing, so it leaves the watch free to ask. The watch's
/// own answers count through [`AuthHealth::note_watch_answer`], which leaves that time alone.
#[derive(Default)]
pub struct AuthHealth {
    /// A 401 was seen and `GET /auth/me` has not said yet whether the session itself is refused.
    suspect: AtomicBool,
    /// The fingerprint of the token the suspected feed sent (0: the session's current one, as the engine's own
    /// account calls are checked against the session generation already).
    suspect_token: AtomicU64,
    /// The fingerprint of the token the sync runner (and its heartbeat) sends; 0 = no runner bound.
    feed_token: AtomicU64,
    /// When `GET /auth/me` was last asked for a suspicion (see [`monotonic_millis`]), plus one; 0 = never.
    last_asked: AtomicU64,
    pub(super) expired: AtomicBool,
    /// When a feed last decided something (a clear or a refusal): milliseconds on [`monotonic_millis`]'s clock, plus
    /// one; 0 = never.
    last_fed: AtomicU64,
    /// How often the runner's own calls were answered (a pull that came back, a beat, the paused tick's check):
    /// [`Self::answers`].
    answers: AtomicU64,
}

impl AuthHealth {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_expired(&self) -> bool {
        self.expired.load(Ordering::Relaxed)
    }

    /// Counts the answers the running engine got from the server; it only goes up. A new one says the server was
    /// reached, as soon as it was: before the queue of the same tick is sent, and while sync is paused.
    pub(crate) fn answers(&self) -> u64 {
        self.answers.load(Ordering::Relaxed)
    }

    fn note_answered(&self) {
        self.answers.fetch_add(1, Ordering::Relaxed);
    }

    /// The session's token as the runner sends it, for the feeds that follow ([`Self::note_api_answer`],
    /// [`Self::note_tick`]): a 401 of a token that is no longer the session's (a password change replaced it while the
    /// old runner still ran) is never held against the session. Only a fingerprint is kept.
    pub(crate) fn bind_feed_token(&self, token: &str) {
        self.feed_token.store(token_fingerprint(token), Ordering::Relaxed);
    }

    /// No runner token is bound: a feed's 401 is about the session's current token.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn unbind_feed_token(&self) {
        self.feed_token.store(0, Ordering::Relaxed);
    }

    /// Whether a 401 is waiting for its confirmation, and the fingerprint of the token it was sent with (0: the
    /// session's current one).
    pub(crate) fn suspect(&self) -> Option<u64> {
        self.suspect
            .load(Ordering::Relaxed)
            .then(|| self.suspect_token.load(Ordering::Relaxed))
    }

    /// The suspicion is over (the session answered, or the token it was about is gone).
    pub(crate) fn clear_suspect(&self) {
        self.suspect.store(false, Ordering::Relaxed);
    }

    /// Beebeeb refused the session itself (a 401 on `GET /auth/me` with its current token): ended now.
    pub(crate) fn note_confirmed_refusal(&self) {
        self.suspect.store(false, Ordering::Relaxed);
        self.expired.store(true, Ordering::Relaxed);
    }

    /// Whether `GET /auth/me` may be asked now for a suspicion: at most once per `gap`. Marks the ask.
    pub(crate) fn ask_due(&self, gap: Duration) -> bool {
        let now = monotonic_millis().saturating_add(1);
        let last = self.last_asked.load(Ordering::Relaxed);
        if last != 0 && now.saturating_sub(last) < gap.as_millis() as u64 {
            return false;
        }
        self.last_asked.store(now, Ordering::Relaxed);
        true
    }

    /// Record the outcome of one API call. `error` is `None` on success,
    /// which always clears the streak and the expired flag — a working
    /// request proves the session is fine again. `Some(e)` on failure
    /// advances the streak only when `e` classifies as an auth (401)
    /// failure via [`classify_operation_error`]; any other error (network
    /// blip, 5xx, …) leaves the streak untouched rather than resetting OR
    /// advancing it, so an unrelated hiccup between two real 401s doesn't
    /// erase the count that matters. `pub`: also called from
    /// `lib.rs`'s `clear_session_impl` to reset the streak on sign-out.
    pub fn note_result(&self, error: Option<&anyhow::Error>) {
        let decided = match error {
            None => {
                self.clear();
                true
            }
            Some(e) if matches!(classify_operation_error(&e.to_string()), OperationFailureClass::Auth) => {
                self.add_refusal();
                true
            }
            Some(_) => false,
        };
        self.stamp_fed_if(decided);
    }

    /// Record the outcome of one of the engine's own API calls (the heartbeat, the sync tick's pull, the paused
    /// tick's check), decided on the HTTP status Beebeeb answered and never on the error's text (task 2521, review
    /// P3-2: a 5xx whose body mentions "401" is not a refusal). `None`: the call worked, which clears the run. A 401
    /// answer adds one. Anything else (offline, a 5xx, a body that did not read) leaves the run as it is.
    pub(super) fn note_api_answer(&self, error: Option<&anyhow::Error>) {
        if error.is_none() {
            self.note_answered();
        }
        let decided = self.count_api_answer(error);
        self.stamp_fed_if(decided);
    }

    /// Task 2535: record the answer of the account's session watch (`app::session_watch`), counted and cleared
    /// exactly as [`Self::note_api_answer`] does (a 401 adds one, an answer clears, anything else leaves the run).
    /// It does NOT count as a feed: were it one, the watch would find the run fed by its own last answer and check
    /// only every other period, so three refusals would take five periods instead of three.
    pub(crate) fn note_watch_answer(&self, error: Option<&anyhow::Error>) {
        // Counted, never stamped: what it decided is not a feed. The watch asks `GET /auth/me` itself, so its 401 is
        // the confirmation.
        match error {
            Some(e) if is_session_refusal(e) => self.note_confirmed_refusal(),
            other => {
                let _decided = self.count_api_answer(other);
            }
        }
    }

    /// Task 2535: whether one of the engine's own feeds (the sync tick, the heartbeat, the paused tick's check, or a
    /// call that went through [`Self::note_result`]) decided something less than `period` ago: an answer that cleared
    /// the run, or a refusal that added one. A feed that failed without deciding (offline, a 5xx, a tick with no
    /// reason) does not count (CP2 row 4.1), nor do the session watch's answers ([`Self::note_watch_answer`]).
    pub(crate) fn fed_within(&self, period: Duration) -> bool {
        match self.last_fed.load(Ordering::Relaxed) {
            0 => false,
            stamped => monotonic_millis().saturating_add(1).saturating_sub(stamped) < period.as_millis() as u64,
        }
    }

    /// The decision of [`Self::note_api_answer`], without the feed's time. `true`: it decided something (an answer
    /// cleared the run, or a 401 added one); `false`: the error says nothing about the session and the run is as it was.
    fn count_api_answer(&self, error: Option<&anyhow::Error>) -> bool {
        match error {
            None => {
                self.clear();
                true
            }
            Some(e) if is_session_refusal(e) => {
                self.add_refusal();
                true
            }
            Some(_) => false,
        }
    }

    /// An answer came back: the run is over.
    fn clear(&self) {
        self.suspect.store(false, Ordering::Relaxed);
        self.expired.store(false, Ordering::Relaxed);
    }

    /// A feed decided something now, when `decided` (see [`Self::fed_within`]); a feed that proved nothing stamps
    /// nothing.
    fn stamp_fed_if(&self, decided: bool) {
        if decided {
            self.last_fed
                .store(monotonic_millis().saturating_add(1), Ordering::Relaxed);
        }
    }

    /// A 401 from a feed: the session is SUSPECT until `GET /auth/me` says (see the note above). It does not end it.
    fn add_refusal(&self) {
        self.suspect_token
            .store(self.feed_token.load(Ordering::Relaxed), Ordering::Relaxed);
        self.suspect.store(true, Ordering::Relaxed);
    }

    /// Task 2521: record one sync tick that returned `Ok`, as ONE sample (the heartbeat counts on its own). A tick
    /// whose pull came back from the server clears the run, as any working call does. A tick whose pull was refused
    /// with a 401 adds one: three in a row and the session is held as ended, and the session watcher closes the vault.
    /// A pull that failed any other way (offline, a 5xx) leaves the run as it is, and so does a tick that neither
    /// reached the server nor carries the reason: only an answer that came back clears.
    ///
    /// One refusal per tick does not space the refusals in time by itself: the tick interval delays a missed tick
    /// instead of firing it at once (`MissedTickBehavior::Delay`), so a tick that ran long is not followed by a burst.
    ///
    /// Like every feed, it stamps the feed's time ([`Self::fed_within`]) only when it decided something: a tick that
    /// came back or was refused. A tick that failed any other way leaves the session watch free to ask.
    pub(super) fn note_tick(&self, tick: &crate::engine_bridge::SyncTickOutcome) {
        let decided = if tick.reached_server {
            self.note_answered();
            self.clear();
            true
        } else if let Some(why) = &tick.pull_failure {
            self.count_api_answer(Some(why))
        } else {
            false
        };
        self.stamp_fed_if(decided);
    }
}

/// A fingerprint of a token, never 0 (0 names the session's current token). It cannot be turned back into the token and
/// is compared only with this function's answer for the session's token.
pub(crate) fn token_fingerprint(token: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    token.hash(&mut hasher);
    hasher.finish() | 1
}

/// Milliseconds since the first call in this process, on the monotonic clock (a wall clock that is set back or
/// forward moves nothing here). The base of [`AuthHealth::fed_within`].
fn monotonic_millis() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Whether `error` is Beebeeb refusing this session: an HTTP 401 answer, read from the error's chain (the API client's
/// `DesktopApiError::HttpStatus`, or a `reqwest` error that carries the status), never from its text. Only this
/// counts toward holding the session as ended.
pub(crate) fn is_session_refusal(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<crate::api_client::DesktopApiError>(),
            Some(crate::api_client::DesktopApiError::HttpStatus { status, .. }) if status.as_u16() == 401
        ) || cause
            .downcast_ref::<reqwest::Error>()
            .and_then(reqwest::Error::status)
            .is_some_and(|status| status.as_u16() == 401)
    })
}

/// Fallback heartbeat cadence (seconds) if the server returns no interval and
/// we send none. The engine asks the server for 20s on session creation (a sane
/// middle ground: live enough for the Bandwidth view, gentle on the API).
pub(super) const DEFAULT_HEARTBEAT_INTERVAL_SECS: i32 = 20;

/// Hard floor so a misconfigured/garbage server interval can never turn the
/// producer into a hot loop hammering the heartbeat endpoint.
pub(super) const MIN_HEARTBEAT_INTERVAL_SECS: i32 = 5;

/// OS family string the server records on the device row. Kept here (not in
/// `lockfile::platform`) so the value matches the read side's `platform`
/// filter exactly (`windows` / `macos` / `linux`).
pub(super) fn platform_str() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        "linux"
    }
}

/// This machine's hostname, or `"unknown"` if the OS won't tell us. Cross-
/// platform via the `hostname` crate (already a dependency for the lock file).
///
/// The device row's display name (`register_session`) uses it, and on macOS the
/// backup source tag (spec §2: no macOS change). The Windows and Linux backup
/// uses [`device_name`], which has no fallback, so a lossy name never starts a
/// `Backups/unknown` folder (spec D9, tasks 1888, 2226).
pub fn hostname_or_unknown() -> String {
    hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Spec D9 (tasks 1888, 2226): this machine's name, or `None` when the OS will not give one that is valid Unicode. The
/// backup mirror and the backup source key use this: with `None` they make nothing, so a lossy name never starts a
/// second `Backups/<device>` folder. [`hostname_or_unknown`] stays for the device row's display name and the lock file.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn device_name() -> Option<String> {
    hostname::get().ok().and_then(|s| s.into_string().ok())
}

/// The desktop crate version, surfaced on the device row as `bb_version`.
pub(super) fn bb_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The latest engine status + the file currently in flight, written by the sync
/// loop and read by the heartbeat producer. Cheap to lock (updated once per tick
/// / read once per beat).
#[derive(Debug, Clone, Default)]
pub(super) struct TelemetryState {
    /// One of the `engine-status` strings the loop emits: `running` / `idle` /
    /// `syncing` / `paused` / `error` / `stopped`.
    pub(super) engine_state: String,
    /// The name of a file actively transferring, if the loop knows one. `None`
    /// when nothing is in flight (the producer then omits `current_file`).
    pub(super) current_file: Option<String>,
}

#[derive(Debug, Default)]
pub(super) struct SyncCompleteNotificationState {
    pub(super) saw_active_sync: bool,
}

impl SyncCompleteNotificationState {
    pub(super) fn observe(&mut self, sync_activity_seen: bool, in_flight_after: u32, unresolved_after: u32) -> bool {
        if sync_activity_seen {
            self.saw_active_sync = true;
        }

        let caught_up = in_flight_after == 0 && unresolved_after == 0;
        if self.saw_active_sync && caught_up {
            self.saw_active_sync = false;
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct QuotaWarningNotificationState {
    pub(super) was_over_threshold: bool,
}

impl QuotaWarningNotificationState {
    pub(super) fn observe(&mut self, local_cache_limit_bytes: Option<i64>, local_cache_bytes: i64) -> bool {
        let over_threshold = local_cache_over_warning_threshold(local_cache_limit_bytes, local_cache_bytes);
        let should_notify = over_threshold && !self.was_over_threshold;
        self.was_over_threshold = over_threshold;
        should_notify
    }
}

/// Map the runner's internal engine-state string to the lowercase heartbeat
/// status the read side (web `devices.tsx`, the desktop Bandwidth view) maps to
/// a display label. The CLI uses the same lowercase vocabulary, so a mixed
/// CLI+desktop account renders consistently.
///
/// - `paused`            → `paused`  (user paused sync)
/// - `syncing`           → `syncing` (files in flight)
/// - `error`             → `error`
/// - `running` / `idle`  → `watching` when the engine is alive and caught up
/// - anything else        → `idle`    (stopped / unknown — a degraded default)
pub(super) fn engine_state_to_heartbeat_status(engine_state: &str, files_in_flight: i64) -> &'static str {
    match engine_state {
        "paused" => "paused",
        "error" => "error",
        // Prefer the live "syncing" signal whenever work is actually in flight,
        // even if the loop's last emitted state was the post-tick "idle".
        _ if files_in_flight > 0 => "syncing",
        "syncing" => "syncing",
        "running" | "idle" => "watching",
        _ => "idle",
    }
}

/// Wall-clock seconds between two `now_secs()` readings, floored at 1. Used as
/// the speed denominator so a delayed/suspended loop reports true speed (bytes
/// over REAL elapsed time) instead of dividing by the nominal interval. The
/// floor guards against divide-by-zero (two beats in one second) and a clock
/// that stepped backwards (returns 1, not a negative).
pub(super) fn beat_elapsed_secs(now: i64, last_beat: i64) -> i64 {
    (now - last_beat).max(1)
}

/// A cheap snapshot of sync progress derived entirely from the state DB — no
/// transfer-loop instrumentation. Counts/bytes are computed from rows already
/// maintained by the sync engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct SyncSnapshot {
    /// Files fully present locally (`Local` status) — "synced".
    pub(super) files_synced: i64,
    /// All non-folder rows the engine tracks — the denominator.
    pub(super) files_total: i64,
    /// Files actively downloading or uploading right now.
    pub(super) files_in_flight: i64,
    /// Sum of `size_bytes` for `Local` files (bytes that have landed locally).
    pub(super) bytes_synced: i64,
    /// Sum of `size_bytes` across all tracked non-folder files.
    pub(super) bytes_total: i64,
}

/// The last beat's numbers and the change mark they were summed at, so an unchanged files table is not read again.
#[derive(Default)]
pub(super) struct SnapshotCache {
    mark: Option<(i64, i64)>,
    snap: SyncSnapshot,
}

/// Snapshot the state DB. Best-effort: a failed query degrades the counts to zero rather than failing the whole
/// heartbeat. Folders are excluded from counts and byte sums; they carry no transferable payload.
pub(super) fn snapshot_sync_state(db: &StateDb, cache: &mut SnapshotCache) -> SyncSnapshot {
    match db.file_totals_since(&mut cache.mark) {
        Ok(Some([files_synced, files_total, files_in_flight, bytes_synced, bytes_total])) => {
            cache.snap = SyncSnapshot {
                files_synced,
                files_total,
                files_in_flight,
                bytes_synced,
                bytes_total,
            };
        }
        Ok(None) => {}
        Err(e) => {
            tracing::debug!(error = %e, "heartbeat file totals failed");
            *cache = SnapshotCache::default();
        }
    }
    cache.snap
}

/// Build the heartbeat body for one beat from the engine state + a DB snapshot.
///
/// **Speed source (P1 fix — task 0810):** `speed_bps` is now derived from the
/// *wire-byte counters* drained from the chunk loops, NOT from file-completion
/// deltas (`bytes_synced` diff). The old approach produced `speed_bps = 0`
/// during active transfers because mid-transfer files have status
/// `Downloading`/`Uploading`, not `Local`, so their bytes were excluded from
/// `bytes_synced`. The wire counters count every chunk byte as it passes through
/// the hot path, giving a true real-time transfer speed. `bytes_synced` is
/// retained only for cumulative progress display (files landed / total bytes).
pub(super) fn build_heartbeat(
    telemetry: &TelemetryState,
    snap: SyncSnapshot,
    wire_up: u64,
    wire_down: u64,
    elapsed_secs: i64,
) -> HeartbeatBody {
    let status = engine_state_to_heartbeat_status(&telemetry.engine_state, snap.files_in_flight);

    // True wire speed: total bytes that crossed the network this beat divided
    // by the real elapsed interval. Both counters are reset to 0 by the
    // `drain()` call in the producer loop, so this is a per-beat delta.
    let wire_total = wire_up.saturating_add(wire_down);
    let speed_bps = if elapsed_secs > 0 && wire_total > 0 {
        Some((wire_total / elapsed_secs as u64) as i64)
    } else {
        Some(0)
    };

    // current_file only makes sense while we're actually moving bytes.
    let current_file = if snap.files_in_flight > 0 {
        telemetry.current_file.clone()
    } else {
        None
    };

    HeartbeatBody {
        status: status.to_string(),
        files_synced: Some(snap.files_synced),
        files_total: Some(snap.files_total),
        bytes_synced: Some(snap.bytes_synced),
        bytes_total: Some(snap.bytes_total),
        current_file,
        speed_bps,
        detail: None,
    }
}

/// Normalize a sync-root path so the SAME folder always produces the SAME key
/// the server dedupes on (task 0833). `register_session` runs on every engine
/// spawn (app restart, re-login, reconnect); without a stable key the server
/// would append a new `client_sessions` row each time and the folder would show
/// up multiple times in the device/sync list.
///
/// - **Windows:** the filesystem is case-insensitive and accepts both `\` and
///   `/`, and the same folder can be reached via different drive-letter casing
///   (`C:\X` vs `c:\x`). We canonicalize when possible (resolves `..`/symlinks
///   and yields a consistent form; canonicalize can fail e.g. if the folder is
///   temporarily missing, so we fall back to the raw path), strip the `\\?\`
///   verbatim/UNC prefix `canonicalize` adds, then lowercase and convert `\` to
///   `/` for a stable comparison key. The server can still resolve a normal
///   path from this form.
/// - **Unix:** the filesystem is case-sensitive, so we leave the path as-is
///   (only resolving via canonicalize when it succeeds, to collapse `..` and
///   symlinks; the case is preserved).
pub(super) fn normalize_sync_path(sync_root: &Path) -> String {
    let resolved = std::fs::canonicalize(sync_root).unwrap_or_else(|_| sync_root.to_path_buf());

    #[cfg(windows)]
    {
        let s = resolved.to_string_lossy();
        // Strip the verbatim/UNC prefix std::fs::canonicalize adds on Windows.
        let s = s
            .strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{rest}"))
            .unwrap_or_else(|| s.strip_prefix(r"\\?\").unwrap_or(&s).to_string());
        s.replace('\\', "/").to_lowercase()
    }

    #[cfg(not(windows))]
    {
        resolved.to_string_lossy().into_owned()
    }
}

/// Register THIS device + open ONE sync session, best-effort.
///
/// Idempotent on the device (server UPSERTs on hostname+platform); the session
/// is opened once per engine spawn. Returns `Some((session_id, interval))` on
/// success. **A failure here must NOT break login / the engine** — every error
/// path logs and returns `None`, and the caller simply runs the engine without
/// a heartbeat producer. The Bandwidth view degrades to "no live session" — the
/// sync engine itself is unaffected.
pub(super) async fn register_session(
    api: &ApiClient,
    sync_root: &Path,
    auth_health: &AuthHealth,
) -> Option<(String, i32)> {
    let hostname = hostname_or_unknown();
    let device = match api.register_device(&hostname, platform_str(), bb_version()).await {
        Ok(d) => {
            auth_health.note_api_answer(None);
            d
        }
        Err(e) => {
            // A 401 here is Beebeeb refusing the session itself (a 5xx or no answer decides nothing).
            auth_health.note_api_answer(Some(&e));
            tracing::warn!(error = %e, "client device registration failed; running engine without heartbeat telemetry");
            return None;
        }
    };

    let local_path = normalize_sync_path(sync_root);
    let session = match api
        .create_session(
            &device.id,
            "Beebeeb Desktop",
            "sync",
            Some(&local_path),
            "/",
            DEFAULT_HEARTBEAT_INTERVAL_SECS,
        )
        .await
    {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, device_id = %device.id, "client sync-session creation failed; running engine without heartbeat telemetry");
            return None;
        }
    };

    // Honour the server's echoed interval (it may clamp/override ours), floored
    // so a bad value can't spin the producer.
    let interval = session
        .heartbeat_interval_secs
        .unwrap_or(DEFAULT_HEARTBEAT_INTERVAL_SECS)
        .max(MIN_HEARTBEAT_INTERVAL_SECS);

    tracing::info!(session_id = %session.id, interval, "client sync session registered; heartbeat producer starting");
    Some((session.id, interval))
}

/// Spawn the heartbeat producer task. It beats every `interval` seconds until
/// `cancel` fires (the runner loop exiting on logout/lock/shutdown), reading the
/// shared `telemetry` + `sync_paused` and snapshotting `db` each beat. Holds its
/// own `Arc<ApiClient>` + `Arc<StateDb>` clones, which drop with the task on
/// cancel — releasing the session token / DB handle alongside the rest of the
/// engine.
#[allow(clippy::too_many_arguments)] // one call site; a params struct would only move the list
pub(super) fn spawn_heartbeat_producer(
    api: Arc<ApiClient>,
    db: Arc<StateDb>,
    session_id: String,
    interval_secs: i32,
    telemetry: Arc<Mutex<TelemetryState>>,
    sync_paused: Arc<AtomicBool>,
    wire: Arc<WireCounters>,
    auth_health: Arc<AuthHealth>,
    mut cancel: oneshot::Receiver<()>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let interval = Duration::from_secs(interval_secs.max(MIN_HEARTBEAT_INTERVAL_SECS) as u64);
        let mut ticker = tokio::time::interval(interval);
        // Task 2521: a beat that ran late (a slow answer, a PC that slept) delays the next one instead of a burst of the
        // missed beats, whose refusals would otherwise land milliseconds apart and count as the whole run.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Track the WALL-CLOCK time of the last beat so the speed denominator is
        // the real elapsed interval, not the configured one.
        let mut last_beat_secs = now_secs();
        let mut snapshot_cache = SnapshotCache::default();

        loop {
            tokio::select! {
                biased;
                _ = &mut cancel => break,
                _ = ticker.tick() => {
                    // Snapshot the engine's live telemetry + the DB.
                    let telem = telemetry.lock().map(|g| g.clone()).unwrap_or_default();
                    let snap = snapshot_sync_state(&db, &mut snapshot_cache);

                    // Actual wall-clock seconds since the previous beat (floored
                    // at 1) — the real speed denominator, not the nominal interval.
                    let now = now_secs();
                    let elapsed_secs = beat_elapsed_secs(now, last_beat_secs);

                    // Drain the wire counters ONCE per beat (swap to 0) so the
                    // values are the delta since the last beat, not a cumulative total.
                    let (wire_up, wire_down) = wire.drain();

                    // P3 — persist the bandwidth sample to state.db for the 20h chart.
                    // Best-effort: a write failure is not fatal; the chart may just
                    // have a gap for that beat. `elapsed_secs` is the actual beat
                    // period (real clock, not nominal), stored as the denominator so
                    // the read side can reconstruct the rate.
                    if let Err(e) = db.insert_bandwidth_sample(now, wire_up, wire_down, elapsed_secs as u32) {
                        tracing::debug!(error = %e, "bandwidth_samples write failed; beat will be missing from chart");
                    }
                    // Prune samples older than ~25h (25 * 3600) to bound DB growth.
                    let _ = db.prune_bandwidth_samples(now - 25 * 3600);

                    // Respect pause/lock: never report "syncing" while paused —
                    // overwrite the mapped status with a flat "paused" beat so
                    // the read side shows the user's intent, not stale activity.
                    let body = if sync_paused.load(Ordering::Relaxed) {
                        HeartbeatBody {
                            status: "paused".to_string(),
                            files_synced: Some(snap.files_synced),
                            files_total: Some(snap.files_total),
                            bytes_synced: Some(snap.bytes_synced),
                            bytes_total: Some(snap.bytes_total),
                            current_file: None,
                            speed_bps: Some(0),
                            detail: None,
                        }
                    } else {
                        build_heartbeat(&telem, snap, wire_up, wire_down, elapsed_secs)
                    };

                    last_beat_secs = now;

                    match api.post_heartbeat(&session_id, &body).await {
                        Ok(()) => auth_health.note_api_answer(None),
                        Err(e) => {
                            // Fire-and-forget: a missed beat is non-fatal (the next
                            // beat refreshes the row). Network blips + token-rotation
                            // 401s are expected; log at debug to avoid noise.
                            tracing::debug!(error = %e, "heartbeat post failed; will retry next beat");
                            auth_health.note_api_answer(Some(&e));
                        }
                    }
                }
            }
        }
        tracing::debug!(session_id = %session_id, "heartbeat producer stopped");
    })
}

/// CP2 row 4.1 (lead, 2026-11-15): only a feed that decided something about the session keeps the session watch quiet.
/// Mutant: the stamp back at each feed's top (`self.stamp_fed_if(true)` in `note_api_answer`, `note_tick` and
/// `note_result`): `a_feed_that_decided_nothing_leaves_the_watch_free_to_ask` goes red.
#[cfg(test)]
mod fed_tests {
    use super::*;

    /// Longer than any test runs: "fed within" then means "fed at all".
    const PERIOD: Duration = Duration::from_secs(600);

    /// Beebeeb's answer `status`, as the API client returns it (`DesktopApiError::HttpStatus` in the chain).
    fn answered(status: u16) -> anyhow::Error {
        anyhow::Error::from(crate::api_client::DesktopApiError::HttpStatus {
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            snippet: String::new(),
            retry_after_secs: None,
        })
    }

    fn offline() -> anyhow::Error {
        anyhow::anyhow!("error sending request: connection refused")
    }

    fn tick(reached_server: bool, pull_failure: Option<anyhow::Error>) -> crate::engine_bridge::SyncTickOutcome {
        crate::engine_bridge::SyncTickOutcome {
            reached_server,
            pull_failure,
            ..Default::default()
        }
    }

    #[test]
    fn a_feed_that_decided_nothing_leaves_the_watch_free_to_ask() {
        let health = AuthHealth::new();
        health.note_api_answer(Some(&offline()));
        health.note_api_answer(Some(&answered(503)));
        health.note_api_answer(Some(&answered(403)));
        health.note_tick(&tick(false, Some(offline())));
        health.note_tick(&tick(false, Some(answered(502))));
        health.note_tick(&tick(false, None));
        health.note_result(Some(&anyhow::anyhow!("HTTP 500 Internal Server Error: db unavailable")));
        assert!(
            !health.fed_within(PERIOD),
            "offline, a 5xx, a 403 and a tick with no reason prove nothing: the watch may ask"
        );
        assert!(!health.is_expired());
    }

    #[test]
    fn each_feed_that_decided_keeps_the_watch_quiet() {
        type Feed = (&'static str, fn(&AuthHealth));
        let feeds: [Feed; 6] = [
            ("an answer to the engine's own call", |h| h.note_api_answer(None)),
            ("a 401 to the engine's own call", |h| {
                h.note_api_answer(Some(&answered(401)))
            }),
            ("a tick whose pull came back", |h| h.note_tick(&tick(true, None))),
            ("a tick whose pull was refused", |h| {
                h.note_tick(&tick(false, Some(answered(401))))
            }),
            ("a call that worked", |h| h.note_result(None)),
            ("a call that was refused", |h| {
                h.note_result(Some(&anyhow::anyhow!("HTTP 401 Unauthorized: invalid token")))
            }),
        ];
        for (what, feed) in feeds {
            let health = AuthHealth::new();
            assert!(!health.fed_within(PERIOD), "never fed before the feed");
            feed(&health);
            assert!(
                health.fed_within(PERIOD),
                "{what} decided something: the watch stays quiet"
            );
        }
    }

    #[test]
    fn the_watchs_own_answers_count_and_are_never_a_feed() {
        let health = AuthHealth::new();
        health.note_watch_answer(None);
        health.note_watch_answer(Some(&answered(503)));
        health.note_watch_answer(Some(&offline()));
        assert!(!health.fed_within(PERIOD), "the watch's answers are not a feed");
        assert!(!health.is_expired(), "an answer, a 5xx and offline are no refusal");
        // mac-271: ONE refusal holds the session as ended (it was the third in a row).
        health.note_watch_answer(Some(&answered(401)));
        assert!(health.is_expired(), "one refusal holds the session as ended");
        assert!(!health.fed_within(PERIOD));
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;

    const ROWS: usize = 300_000;

    fn seeded(rows: usize) -> (tempfile::TempDir, StateDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        other_connection(&dir)
            .execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                 INSERT INTO files (file_id, path, status, size_bytes, item_kind, content_hash, local_hash)
                 SELECT printf('id-%08d', i), printf('folder %d/some file name %08d.jpeg', i / 500, i),
                        CASE i % 10 WHEN 0 THEN 'local' ELSE 'cloud_only' END, i, 'file',
                        hex(zeroblob(32)), hex(zeroblob(32))
                 FROM n",
                [rows as i64],
            )
            .unwrap();
        (dir, db)
    }

    fn other_connection(dir: &tempfile::TempDir) -> rusqlite::Connection {
        rusqlite::Connection::open(dir.path().join("state.db")).unwrap()
    }

    /// The heartbeat's numbers as the row-by-row code before the SQL sums computed them.
    fn by_rows(db: &StateDb) -> SyncSnapshot {
        let mut snap = SyncSnapshot::default();
        for entry in db.list_files().unwrap().iter().filter(|e| !e.is_dir()) {
            snap.files_total += 1;
            snap.bytes_total = snap.bytes_total.saturating_add(entry.size_bytes.max(0));
            if entry.status == FileStatus::Local {
                snap.files_synced += 1;
                snap.bytes_synced = snap.bytes_synced.saturating_add(entry.size_bytes.max(0));
            }
            if matches!(entry.status, FileStatus::Downloading | FileStatus::Uploading) {
                snap.files_in_flight += 1;
            }
        }
        snap
    }

    #[test]
    fn unchanged_beats_read_no_file_rows_and_a_changed_one_is_quick() {
        let (_dir, db) = seeded(ROWS);
        let mut cache = SnapshotCache::default();
        let first = snapshot_sync_state(&db, &mut cache);
        assert_eq!((first.files_total, first.files_synced), (ROWS as i64, ROWS as i64 / 10));

        let before = StateDb::file_rows_read_for_test();
        assert_eq!(snapshot_sync_state(&db, &mut cache), first);
        // The beat's own write to the database is no change of the files.
        db.insert_bandwidth_sample(1, 0, 0, 20).unwrap();
        assert_eq!(snapshot_sync_state(&db, &mut cache), first);
        assert_eq!(
            StateDb::file_rows_read_for_test() - before,
            0,
            "file rows read by unchanged beats"
        );

        db.set_status("id-00000001", FileStatus::Uploading).unwrap();
        let started = std::time::Instant::now();
        let changed = snapshot_sync_state(&db, &mut cache);
        let took = started.elapsed();
        assert_eq!(changed.files_in_flight, 1);
        // SQLite is optimized in every profile (`[profile.dev.package.libsqlite3-sys]`), and the sums are SQL.
        // Wide enough for a busy CI machine (253 ms on Windows, 2026-12-22); the rows read above are the real guard.
        assert!(took < Duration::from_secs(1), "a beat after a change took {took:?}");
        println!("a beat after a change over {ROWS} rows: {took:?}");
    }

    #[test]
    fn the_sums_equal_the_row_by_row_numbers_and_every_change_is_seen() {
        let (dir, db) = seeded(0);
        let other = other_connection(&dir);
        let statuses = [
            "cloud_only",
            "downloading",
            "local",
            "uploading",
            "conflict",
            "error",
            "trashing",
            "a status from a newer build",
        ];
        let mut i = 0i64;
        for status in statuses {
            for kind in ["file", "folder", "a kind from a newer build"] {
                for size in [-5i64, 0, 7, 1 << 40] {
                    i += 1;
                    other
                        .execute(
                            "INSERT INTO files (file_id, path, status, size_bytes, item_kind) VALUES (?1, ?1, ?2, ?3, ?4)",
                            rusqlite::params![format!("m{i}"), status, size + i, kind],
                        )
                        .unwrap();
                }
            }
        }
        let mut cache = SnapshotCache::default();
        let mut check = |what: &str| {
            let snap = snapshot_sync_state(&db, &mut cache);
            assert_eq!(snap, by_rows(&db), "{what}");
            snap
        };
        let start = check("the mixed set");
        assert!(start.files_in_flight > 0 && start.bytes_synced > 0);

        db.set_status("m1", FileStatus::Local).unwrap();
        assert_ne!(check("this connection's status change"), start);
        db.set_size_bytes("m1", 12_345).unwrap();
        check("this connection's size change");
        db.delete_file("m1").unwrap();
        check("this connection's removal");
        other.execute("DELETE FROM files WHERE file_id = 'm2'", []).unwrap();
        check("another connection's removal");
        other
            .execute("UPDATE files SET size_bytes = ?1 WHERE status = 'local'", [i64::MAX])
            .unwrap();
        assert_eq!(check("sizes past the integer's range").bytes_synced, i64::MAX);
    }
}
