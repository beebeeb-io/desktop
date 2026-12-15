//! The support bundle (Settings > General > Diagnostics > Export, DW-0790b): a file the person can read before they
//! send it, saved in their Downloads folder. One file, JSON, `format` 2:
//!
//! - `app`: the build (version, channel, commit), as the host says it;
//! - `system`: the operating system's name and version and the kind of processor, as the host says it;
//! - `state`: what the app was doing, in words: signed in or not (never the email), the screen it shows, sync (its
//!   state, whether it started or why it refused, paused, offline, the session ended, the last error's word, the
//!   Explorer entry), Finder's setup state (macOS, from the host), the lock setting, and the free disk space in round
//!   numbers;
//! - `queue`: the signed-in account's queue counts, an error code and the last error message, as
//!   [`crate::state_db::StateDb::queue_diagnostics_with_paths`] hands them out: every string has already gone through
//!   the engine's export redaction (`crate::diagnostic_redaction`), with the sync folder's own names added to the
//!   names it removes;
//! - `log`: the last lines of the app's own log file (at most [`crate::diagnostic_redaction::LOG_MAX_LINES`] lines and
//!   [`crate::diagnostic_redaction::LOG_MAX_BYTES`] of text),
//!   which the host read back through its own redaction and this file cleans once more
//!   ([`crate::diagnostic_redaction::redact_log_tail`]).
//!
//! The file on disk is the redacted one; there is no unredacted copy. Never: a file or folder name beyond what the
//! log already holds, a path, the account's email, a device name, a key, a token, the master key, a recovery word, a
//! password, anything of the keychain, file contents or the File Provider extension's paths. Every word the host
//! hands in is checked to be a plain word before it is written ([`plain_word`]). Nothing is sent anywhere.
//!
//! [`HOLDS`], [`REMOVED`] and [`KEPT`] are the words a page prints before the person presses Export: one row per
//! section of the file, pinned by a test to the sections the writer writes.
//!
//! For one session only (the press's): the bundle is not written once the session moved on. BLOCKS: a worker's.

use std::io::Write;
use std::path::PathBuf;

use serde::Serialize;

use super::lock_password_api::LockAfter;
use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::diagnostic_redaction::{DiagnosticErrorCode, home_prefixes, redact_log_tail};
use crate::state_db::QueueDiagnostics;
use crate::sync_view::{Explorer, Start};

/// The file's format number. Version 1 held the queue's counts and nothing else.
pub const FORMAT: u32 = 2;

/// What the file holds, one row per section, in the file's order: the section's key and the words a page says for it.
/// A test pins that these are exactly the sections the writer writes (`format` apart). Each is short enough for one
/// row of a dialog (about fifty characters).
pub const HOLDS: [(&str, &str); 5] = [
    ("app", "Beebeeb's version and build"),
    ("system", concat!("System version and processor of ", device_word!())),
    (
        "state",
        concat!("Signed in or not, sync, ", file_manager!(), ", lock, free space"),
    ),
    ("queue", "Queue counts, an error code and the last error message"),
    ("log", "The last lines of Beebeeb's own log"),
];

/// What is taken out before anything is written.
pub const REMOVED: [&str; 3] = [
    "Paths, file and folder names",
    "Sign-in tokens, keys and recovery words",
    "Email addresses and web address details",
];

/// What stays in the words that are left.
pub const KEPT: &str =
    "Words the app knows, numbers, opaque ids and the server address stay; any other word is hidden.";

/// The build the app is, as its host says it. Plain words only (checked on the way in).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppFacts {
    pub version: String,
    pub channel: String,
    pub commit: Option<String>,
}

/// The system the app runs on, as its host says it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemFacts {
    pub os: String,
    pub os_version: String,
    pub arch: String,
}

/// Where the Finder setup stands (macOS), in the closed words of `finder_setup`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinderFacts {
    pub setup: String,
    pub reason: Option<String>,
}

/// What the host adds to the file: the build, the system, Finder's state and the tail of its own log (one line per
/// entry, oldest first).
#[derive(Debug, Clone, Default)]
pub struct HostFacts {
    pub app: AppFacts,
    pub system: SystemFacts,
    pub finder: Option<FinderFacts>,
    pub log: Vec<String>,
}

/// A word the host hands in, as it may be written: letters, digits, spaces and `. _ + - ( )`, at most 40 characters.
/// Anything else (a path, an address, a sentence) is written as `unknown`.
pub fn plain_word(word: &str) -> String {
    let word = word.trim();
    let plain = !word.is_empty()
        && word.chars().count() <= 40
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '+' | '-' | '(' | ')'));
    if plain { word.to_string() } else { "unknown".to_string() }
}

#[derive(Serialize)]
struct AppSection {
    version: String,
    channel: String,
    commit: Option<String>,
}

#[derive(Serialize)]
struct SystemSection {
    os: String,
    os_version: String,
    arch: String,
}

#[derive(Serialize)]
struct SyncSection {
    state: &'static str,
    start: &'static str,
    refused: Option<&'static str>,
    paused: bool,
    offline: bool,
    session_ended: bool,
    last_error: Option<DiagnosticErrorCode>,
    explorer: &'static str,
}

#[derive(Serialize)]
struct FinderSection {
    setup: String,
    reason: Option<String>,
}

#[derive(Serialize)]
struct LockSection {
    app_lock: &'static str,
    after: &'static str,
}

#[derive(Serialize)]
struct DiskSection {
    free_gb: Option<u64>,
}

#[derive(Serialize)]
struct StateSection {
    signed_in: bool,
    gate: &'static str,
    sync: SyncSection,
    finder: Option<FinderSection>,
    lock: LockSection,
    disk: DiskSection,
}

/// The file as written. Its fields are its sections, in this order.
#[derive(Serialize)]
pub(crate) struct Bundle {
    format: u32,
    app: AppSection,
    system: SystemSection,
    state: StateSection,
    queue: QueueDiagnostics,
    log: Vec<String>,
}

/// Where a bundle was saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedBundle {
    pub path: PathBuf,
    /// The file's own name, which holds no name of the person's.
    pub file_name: String,
    /// The folder as a page may name it: an environment name, never the person's own path.
    pub folder: &'static str,
    /// The size of the file as written.
    pub bytes: u64,
    /// How many lines of the app's own log it holds.
    pub log_lines: usize,
}

/// Why no bundle was saved. Fixed sentences only: no OS error, no path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleRefused {
    NotSignedIn,
    /// Nothing has synced on this PC yet (or the state is another account's): there are no queue facts to export.
    NoQueue,
    /// This PC names no Downloads folder.
    NoFolder,
    WriteFailed,
}

impl BundleRefused {
    pub fn words(self) -> &'static str {
        match self {
            Self::NotSignedIn => "Unlock Beebeeb to export a support bundle.",
            Self::NoQueue => concat!(
                "Nothing has synced on ",
                device_word!(),
                " yet, so there is nothing to put in a bundle."
            ),
            Self::NoFolder => concat!(device_word_cap!(), " has no Downloads folder to save the bundle in."),
            Self::WriteFailed => "The bundle could not be saved in your Downloads folder.",
        }
    }
}

/// The bundle's bytes. Pure, so a test reads exactly what is written.
pub(crate) fn bundle_json(bundle: &Bundle) -> Vec<u8> {
    serde_json::to_vec_pretty(bundle).unwrap_or_default()
}

/// Free space as a round number of gigabytes (a gigabyte is a thousand million bytes, as the system says it): whole
/// gigabytes below ten, tens of gigabytes below a hundred, fifties from there. Always rounded down.
pub(crate) fn round_gb(bytes: u64) -> u64 {
    let gb = bytes / 1_000_000_000;
    match gb {
        0..=9 => gb,
        10..=99 => gb / 10 * 10,
        _ => gb / 50 * 50,
    }
}

/// A new file in `folder` named for the second it is saved in; a second bundle in the same second is `-2`, `-3`, ...
/// (never over a file that is there: a person's earlier bundle stays).
fn create_new_file(folder: &std::path::Path, now: i64) -> Result<(String, PathBuf, std::fs::File), BundleRefused> {
    for n in 1..=9 {
        let file_name = if n == 1 {
            format!("beebeeb-support-bundle-{now}.json")
        } else {
            format!("beebeeb-support-bundle-{now}-{n}.json")
        };
        let path = folder.join(&file_name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((file_name, path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(BundleRefused::WriteFailed),
        }
    }
    Err(BundleRefused::WriteFailed)
}

fn gate_word(gate: crate::signin::gate::GateState) -> &'static str {
    use crate::signin::gate::GateState;
    match gate {
        GateState::Ready => "ready",
        GateState::SignedOut => "signed_out",
        GateState::ScreenLocked => "screen_locked",
        GateState::Locked => "locked",
        GateState::NeedsRecoveryPhrase => "needs_recovery_phrase",
        GateState::NoPlan => "no_plan",
        GateState::KeyStoreUnavailable => "key_store_unavailable",
    }
}

fn explorer_word(explorer: Explorer) -> &'static str {
    match explorer {
        Explorer::Unknown => "unknown",
        Explorer::Adding => "adding",
        Explorer::Added => "added",
        Explorer::Failed { .. } => "failed",
    }
}

fn lock_after_word(after: Option<LockAfter>) -> &'static str {
    match after {
        Some(LockAfter::Immediately) => "immediately",
        Some(LockAfter::Minutes5) => "5 minutes",
        Some(LockAfter::Minutes30) => "30 minutes",
        Some(LockAfter::Minutes60) => "60 minutes",
        None => "unknown",
    }
}

impl<C: CredentialStores> Engine<C> {
    /// Save the support bundle of the signed-in account's local state, under `session`.
    pub fn export_support_bundle_for(
        &self,
        session: SessionGeneration,
        host: &HostFacts,
    ) -> Result<SavedBundle, BundleRefused> {
        let folder = dirs::download_dir().ok_or(BundleRefused::NoFolder)?;
        self.export_support_bundle_into(session, &folder, host)
    }

    /// [`Self::export_support_bundle_for`] into `folder` (a test's own).
    pub(crate) fn export_support_bundle_into(
        &self,
        session: SessionGeneration,
        folder: &std::path::Path,
        host: &HostFacts,
    ) -> Result<SavedBundle, BundleRefused> {
        if !self.acct.session_unchanged_since(session) {
            return Err(BundleRefused::NotSignedIn);
        }
        // The sync folder's own names are scrubbed too, as the state database's known names are.
        let extra: Vec<String> = self
            .configured_sync_root()
            .ok()
            .flatten()
            .map(|root| root.to_string_lossy().into_owned())
            .into_iter()
            .collect();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let queue = self
            .local_state()
            .and_then(|state| state.with(|db| db.queue_diagnostics_with_paths(now, &extra)))
            .map_err(|_| BundleRefused::NoQueue)?
            .map_err(|_| BundleRefused::NoQueue)?;
        let state = self.state_section(session, host, &queue);
        let log = redact_log_tail(&host.log, &home_prefixes());
        let log_lines = log.len();
        let bundle = Bundle {
            format: FORMAT,
            app: AppSection {
                version: plain_word(&host.app.version),
                channel: plain_word(&host.app.channel),
                commit: host.app.commit.as_deref().map(plain_word),
            },
            system: SystemSection {
                os: plain_word(&host.system.os),
                os_version: plain_word(&host.system.os_version),
                arch: plain_word(&host.system.arch),
            },
            state,
            queue,
            log,
        };
        // Written only for the session that asked.
        if !self.acct.session_unchanged_since(session) {
            return Err(BundleRefused::NotSignedIn);
        }
        let (file_name, path, mut file) = create_new_file(folder, now)?;
        let bytes = bundle_json(&bundle);
        file.write_all(&bytes)
            .and_then(|()| file.flush())
            .map_err(|_| BundleRefused::WriteFailed)?;
        tracing::info!(
            bytes = bytes.len() as u64,
            lines = log_lines as u64,
            "support bundle saved"
        );
        Ok(SavedBundle {
            path,
            file_name,
            folder: "Downloads",
            bytes: bytes.len() as u64,
            log_lines,
        })
    }

    /// What the app was doing, in words. Every value is a closed word, a flag or a number.
    fn state_section(&self, session: SessionGeneration, host: &HostFacts, queue: &QueueDiagnostics) -> StateSection {
        let view = self.view();
        let (start, refused) = match view.start {
            Start::NotAsked => ("not_asked", None),
            Start::Starting => ("starting", None),
            Start::Running => ("running", None),
            Start::Refused(kind) => ("refused", Some(kind.kind())),
        };
        let app_lock = match self.app_lock_for(session) {
            Ok(true) => "on",
            Ok(false) => "off",
            Err(_) => "unknown",
        };
        let after = self.lock_after_for(session).ok().flatten();
        let free = crate::preview_store::disk_space(&self.config.state_dir).map(|(_, free)| round_gb(free));
        StateSection {
            signed_in: self.has_session(),
            gate: gate_word(self.gate()),
            sync: SyncSection {
                state: view.reported.map_or("not_reported", |state| state.as_str()),
                start,
                refused,
                paused: view.paused,
                offline: view.offline,
                session_ended: view.session_ended,
                last_error: queue.last_error_code,
                explorer: explorer_word(view.explorer),
            },
            finder: host.finder.as_ref().map(|finder| FinderSection {
                setup: plain_word(&finder.setup),
                reason: finder.reason.as_deref().map(plain_word),
            }),
            lock: LockSection {
                app_lock,
                after: lock_after_word(after),
            },
            disk: DiskSection { free_gb: free },
        }
    }
}

#[cfg(test)]
#[path = "support_bundle_api_tests.rs"]
mod export_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_is_a_round_number_rounded_down() {
        assert_eq!(round_gb(0), 0);
        assert_eq!(round_gb(999_999_999), 0);
        assert_eq!(round_gb(7_400_000_000), 7);
        assert_eq!(round_gb(9_999_999_999), 9);
        assert_eq!(round_gb(10_000_000_000), 10);
        assert_eq!(round_gb(47_300_000_000), 40);
        assert_eq!(round_gb(99_999_999_999), 90);
        assert_eq!(round_gb(100_000_000_000), 100);
        assert_eq!(round_gb(149_000_000_000), 100);
        assert_eq!(round_gb(187_000_000_000), 150);
        assert_eq!(round_gb(1_024_000_000_000), 1000);
    }

    #[test]
    fn only_a_plain_word_is_written_as_a_host_gives_it() {
        for plain in [
            "0.9.0-mac.46",
            "test build a1b2c3d",
            "macOS",
            "15.2",
            "aarch64",
            "10 (20348)",
            "alpha",
        ] {
            assert_eq!(plain_word(plain), plain);
        }
        for odd in [
            "",
            "   ",
            "/Users/alice/x",
            "C:\\Users\\alice",
            "anna@example.eu",
            "https://x.example/?token=1",
            "a sentence, with a comma",
            "tab\tinside",
            &"x".repeat(41),
        ] {
            assert_eq!(plain_word(odd), "unknown", "{odd:?}");
        }
        assert_eq!(plain_word("  15.2  "), "15.2");
    }

    #[test]
    fn the_lock_and_gate_words_are_closed_words() {
        assert_eq!(lock_after_word(Some(LockAfter::Minutes5)), "5 minutes");
        assert_eq!(lock_after_word(None), "unknown");
        assert_eq!(gate_word(crate::signin::gate::GateState::Ready), "ready");
        assert_eq!(explorer_word(Explorer::Failed { code: Some(5) }), "failed");
        // The log's caps: the last 500 to 1000 lines, and 256 KB of them at most.
        const {
            assert!(crate::diagnostic_redaction::LOG_MAX_LINES >= 500);
            assert!(crate::diagnostic_redaction::LOG_MAX_LINES <= 1000);
            assert!(crate::diagnostic_redaction::LOG_MAX_BYTES <= 256 * 1024);
        }
    }
}
