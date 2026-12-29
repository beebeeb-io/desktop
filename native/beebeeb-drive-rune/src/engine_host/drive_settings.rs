//! Drive's own settings panes on the real engine: [`EngineDriveSettings`], the `DriveSettings` of the running app.
//!
//! Wired (draws what it read): Storage (use from Beebeeb, the rows by type from the insights' read, the Trash's item
//! count from Beebeeb, the downloaded and kept sizes and the downloaded limit from this PC), Storage insights
//! (DW-0783, b, c, d: the breakdown by type and the largest files worked out on this PC from the file list in the
//! local state database, decrypted names, in memory only), Sync and File Explorer, Bandwidth and Diagnostics;
//! Thumbnails and previews once its host is bound.
//!
//! Storage's "Thumbnails and previews" row reads the engine's preview store (dm-154): what it holds, its cap, and the
//! range a cap may take; Save sets the cap, Clear empties the store. The row shows while the store answers.
//!
//! What each pane still lacks (every one is wired and draws what it has):
//! - Sync and File Explorer: the sync state from the handle's view, Pause and Resume ([`Engine::pause`] /
//!   [`Engine::resume`]), Open at login through the shell's own autostart call (`Platform::set_autostart`, no
//!   registry write of its own), the downloaded and kept sizes, Free up space
//!   ([`Engine::free_up_space`], in the signed-in account's local state through the account-bound handle).
//!   The limit on downloaded copies is stored through the engine ([`Engine::set_transfer_limits_for`]; eviction
//!   works to it; 0 is no limit, and the slider runs from 1 GB to the free space of the Beebeeb folder's disk). Free up
//!   space says the bytes it freed, or that nothing was. Missing: a repair and a turn-off of File Explorer in the
//!   engine crate, an engine that honours "Show sync status".
//! - Keep on this PC (a dialog of Sync and Storage): the folder tree with sizes and the kept set from the local
//!   state, and Apply through the pin change ([`Engine::set_kept`]), refused while sync does not run.
//! - Bandwidth: the two speed limits, read from and stored in this PC's settings file through the engine (its
//!   upload and download paths honour them), and the last 20 hours of traffic from the signed-in account's local
//!   state. Read when the pane opens and after a change, never at launch. Missing: the live figures, the other
//!   devices, a metered state the engine reads and honours, a speed test.
//! - Thumbnails and previews: wired through [`super::drive_previews::PreviewsHost`] (its own module doc).
//! - Diagnostics: App activity (the app's own CPU, memory and transfer rates, sampled while the pane is shown) and the
//!   support bundle (`diagnostics()`); no separate engine module.
//!
//! Whose press: a limit is this PC's own setting, not an account's. It is still changed only under the session it
//! was pressed in (`Engine::session_turn`, read on the window's thread at the press): a session that moved on
//! before the worker ran changes nothing, and says so.
//!
//! Thread rule: nothing here waits on the window's thread but the handle's `view()` (never waits). Three workers per
//! source, each in the order asked: one does every change and the reads of this PC, the second the account's figures (the
//! use, the insights, the Trash), which wait for Beebeeb or walk the file list, the third reads the folder tree for Choose
//! folders alone, so no change waits behind them. A worker starts at its first job. The tree is asked for once the last
//! Apply is through (`keep_out`), so it says what that Apply stored. Each answer goes down one channel, which
//! [`DriveSettings::pump`] drains every frame.
//!
//! A switch or a limit shows the person's choice at the press ([`Pressed`]); the answer that follows every change says
//! what was stored, so a change that did not happen goes back, with its words.
//!
//! Whose answer (review of desktop#377, P2-5; the model is `engine_host/this_pc.rs`): every job carries the account
//! it was asked for and a generation, and every answer the generation and the account it is for (none when the
//! account was not the same after the work as before it). `pump` compares the gate and the account FIRST: a change
//! drops what the window holds and starts a new generation, and only then are the worker's answers taken in, each
//! only when its generation is the current one and its account the one the window sees. Every reader hands out
//! nothing unless the vault is open and the signed-in account is the one the answer was read for. A change (Pause,
//! Open at login, Free up space, Keep) runs only while the account that asked is still signed in with the vault
//! open; a change that did not happen is said in the window's toast.
//!
//! Whose state (task 2488): the local state database can still belong to an EARLIER account after a sign-out that
//! keeps local data. Nothing is read from it unless its recorded owner is the signed-in account
//! ([`DriveEngine::owns`]); otherwise the local sizes and the folder tree answer empty.
//!
//! When it reads (P2-3): Insights reads every row of the account and the local sizes are sums over them, so only for the
//! pane that is shown: when it opens and what is held is older than [`INSIGHTS_FRESH_FOR`] or from before a sync that
//! ended, and again when a sync ends while it is shown. What is held stays drawn until the new figures land. The folder
//! tree reads every row too, and only Keep on this PC draws it: it is read when that dialog opens
//! ([`DriveSettings::keep_opened`]), never for a pane. With Settings closed, or the window closed to the tray, a sync only
//! marks them old; the open pane is read when the window shows again. A sync that ends during a read has it done once
//! more. The use, Open at login and the preview store's figures are small and are read at a sign-in and an unlock. Not at
//! launch, no periodic timer. A lock, a sign-out or another account drops them all.
//!
//! Must not: log a name, a path or an id; keep a name in memory while the vault is locked or no one is signed in;
//! draw a value it has not read.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::settings_api::AccountCallError;
use beebeeb_engine::app::speed_test_api::{SpeedFigure, SpeedStep};
use beebeeb_engine::app::support_bundle_api::{BundleRefused, HostFacts, SavedBundle};
use beebeeb_engine::app::transfer_limits_api::{TransferLimits, TransferLimitsChange};
use beebeeb_engine::app::{CredentialStores, Engine, ExplorerChangeRefused, LocalStateRefused};
use beebeeb_engine::backup_protect::BackupsTree;
use beebeeb_engine::config::DesktopConfig;
use beebeeb_engine::drive_v2::model;
use beebeeb_engine::signin::gate::GateState;
use beebeeb_engine::state_db::{BandwidthSample, FileEntry, StateDb};
use beebeeb_engine::sync_view::{Explorer, SyncView};

use super::log;
use crate::frames::settings::Pane;
use crate::frames::settings::bandwidth_data::{live_flows, Bandwidth, Direction, History, SpeedTest, Step};
use crate::frames::settings::diagnostics::{Bundle, Diagnostics};
use crate::frames::settings::drive::{
    Control, DriveSettings, Insights, InsightsData, Kept, KeptOnPc, KindShare, LargeFile, Limit, Repair, Storage,
    SyncPane, SyncProgress, SyncStatus, UseKind,
};
use crate::frames::settings::keep::{Folder, Keep};
use crate::shell::platform::Platform;

#[path = "drive_settings_reads.rs"]
mod reads;
#[path = "drive_settings_tools.rs"]
pub(crate) mod tools;
// "Show sync status on files".
#[path = "app_activity.rs"]
pub(crate) mod app_activity;
pub(crate) use reads::*;
use tools::Os;
pub use tools::SPEED_TEST_ON;

#[cfg(test)]
#[path = "drive_settings_tests.rs"]
mod tests;

/// The preview store counts in GiB (its `MIN_CAP_BYTES`); the pane counts and sends in the same unit and labels it GB
/// as macOS does for storage, so the store's minimum and default round-trip.
const PREVIEW_GB: u64 = 1024 * 1024 * 1024;

/// The slider for the preview cap, in the store's unit.
fn preview_limit(low: u64, cap: u64, high: u64) -> Limit {
    let gb = |b: u64| u32::try_from(b / PREVIEW_GB).unwrap_or(u32::MAX);
    let (min_gb, cap_gb) = (gb(low).max(1), gb(cap).max(1));
    // No known free space: the slider still gets a bounded range.
    let max_gb = gb(high).min(10_000).max(cap_gb).max(min_gb);
    let at = if max_gb > min_gb {
        (cap_gb.saturating_sub(min_gb) as f32 / (max_gb - min_gb) as f32).clamp(0.0, 1.0)
    } else {
        1.0
    };
    Limit { gb: cap_gb, min_gb, max_gb, at, says: String::new() }
}

#[cfg(test)]
mod preview_unit_tests {
    use super::*;
    use beebeeb_engine::preview_store::{cap_range, default_cap_bytes, MIN_CAP_BYTES};

    #[test]
    fn default_shows_20_and_minimum_is_accepted_by_the_store() {
        let disk = 1000 * PREVIEW_GB;
        let (low, high) = cap_range(Some(disk / 4));
        let l = preview_limit(low, default_cap_bytes(disk), high);
        assert_eq!(l.gb, 20);
        assert_eq!(u64::from(l.min_gb) * PREVIEW_GB, MIN_CAP_BYTES);
        assert!(u64::from(l.min_gb) * PREVIEW_GB >= MIN_CAP_BYTES);
        assert_eq!(u64::from(l.max_gb) * PREVIEW_GB, high);
    }

    #[test]
    fn small_disk_default_is_a_tenth() {
        let disk = 100 * PREVIEW_GB;
        let (low, high) = cap_range(Some(disk / 2));
        let l = preview_limit(low, default_cap_bytes(disk), high);
        assert_eq!(l.gb, 10);
        assert_eq!(l.max_gb, 25);
    }
}


#[cfg(test)]
mod use_rows_tests {
    use super::*;

    fn share(name: &str, says: &str) -> KindShare {
        KindShare {
            name: name.into(),
            says: says.into(),
            share: 1.0,
        }
    }

    /// Every kind the insights can name (`kind_name`: Backups, Media, Documents, Other) has its own title on Storage,
    /// and only the true rest is "Other files" (RC23: Backups and Other were both "Other files").
    #[test]
    fn every_kind_the_engine_names_has_its_own_title() {
        let roots = vec!["backups".to_string()];
        let names: Vec<&str> = [
            "Backups/Invented phone/Invented backed.jpg",
            "Trip/Invented shot.jpg",
            "Invented plan.pdf",
            "Invented song.mp3",
        ]
        .iter()
        .map(|path| kind_name(path, &roots))
        .collect();
        assert_eq!(names, ["Backups", "Media", "Documents", "Other"], "the engine's kinds");
        let kinds: Vec<KindShare> = names.iter().map(|name| share(name, "1 GB \u{b7} 2 files")).collect();
        let rows = use_rows(&kinds);
        let titles: Vec<&str> = rows.iter().map(|(_, title, _)| *title).collect();
        // Documents and Other are both the Files row: one row, the sum.
        assert_eq!(titles, ["Other files", "Photos and media"]);
        assert_eq!(rows[0].2, "3 GB", "Backups + Documents + Other");
        for (i, title) in titles.iter().enumerate() {
            assert!(!titles[..i].contains(title), "{title} is drawn twice");
        }
        assert!(
            rows[1].2 == "1 GB",
            "the size, without the count"
        );
        // Only "Other" is the rest.
        for name in ["Media", "Documents"] {
            assert_ne!(use_row(name).1, "Other files", "{name}");
        }
    }

    /// A kind this version does not know is the rest too, and the title is still drawn once.
    #[test]
    fn two_rows_never_share_a_title() {
        let kinds = [
            share("Other", "225 GB \u{b7} 9 files"),
            share("Invented kind", "94.1 MB \u{b7} 3 files"),
            share("Media", "5 MB \u{b7} 1 file"),
        ];
        let rows = use_rows(&kinds);
        let titles: Vec<&str> = rows.iter().map(|(_, title, _)| *title).collect();
        assert_eq!(titles, ["Other files", "Photos and media"]);
        assert_eq!(rows[0].2, "225.1 GB", "the rest is summed");
    }

    /// Documents and Other are one Files row: the sum (frame: 234.4 MB + 52.7 MB = 287.1 MB).
    #[test]
    fn files_row_is_the_sum_of_other_and_documents() {
        let rows = use_rows(&[share("Other", "234.4 MB \u{b7} 9 files"), share("Documents", "52.7 MB \u{b7} 3 files")]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].2, "287.1 MB");
    }
}

/// How recently insights must have been read for `opened` not to ask again.
/// How often Bandwidth's "Right now" reads the engine's newest transfer sample while the pane is shown.
const RATE_EVERY: Duration = Duration::from_secs(2);
/// A transfer sample older than this is no "right now" (the recorder samples every 20 seconds).
const RATE_FRESH_SECS: i64 = 45;

/// The engine's newest transfer rate (up, down bytes per second); `None`: nothing recorded, or too old to be now.
fn read_rate<E: DriveEngine>(engine: &E) -> Option<(u64, u64)> {
    let sample = engine
        .local_state(|db| db.latest_bandwidth_sample())
        .ok()
        .and_then(Result::ok)
        .flatten()?;
    if chrono::Local::now().timestamp() - sample.sampled_at > RATE_FRESH_SECS {
        return None;
    }
    let secs = u64::from(sample.period_secs.max(1));
    Some((sample.up_bytes / secs, sample.down_bytes / secs))
}

pub const INSIGHTS_FRESH_FOR: Duration = Duration::from_secs(30);
/// How long the Trash's listed size is said again while its count and this engine's moves are the same.
const TRASH_SAID_FOR: Duration = Duration::from_secs(10 * 60);
/// The largest files the page lists by name; the rest of the top 50 is "And N more, down to …".
const LARGEST_SHOWN: usize = 7;
const LARGEST_TOP: usize = 50;
/// How long a path may be before the page cuts it in the middle (the file name always stays whole).
const PATH_SHOWN: usize = 49;

/// What Storage insights says when it cannot load. Fixed sentences: never a server's words or a path.
pub const INSIGHTS_OFFLINE: &str = "Couldn't reach Beebeeb. Check your connection and try again.";
pub const INSIGHTS_FAILED: &str = "Couldn't work out where your storage goes. Try again.";
pub const INSIGHTS_LOCKED: &str = "Unlock Beebeeb to see where your storage goes.";

/// What the window says when a change the person asked for did not happen. Fixed sentences.
pub const KEEP_NOT_SYNCING: &str = "Sync isn't running, so the folders were not changed.";
pub const KEEP_FAILED: &str = concat!("Couldn't change what is kept on ", beebeeb_engine::device_word!(), ". Try again.");
pub const FREE_UP_FAILED: &str = concat!("Couldn't free up space on ", beebeeb_engine::device_word!(), ". Try again.");
pub const PAUSE_FAILED: &str = "Couldn't pause or resume sync. Try again.";
pub const OPEN_AT_LOGIN_FAILED: &str = "Couldn't change Open at login. Try again.";
/// A change asked while no one is signed in with the vault open, or by an account that has left since.
pub const CHANGE_LOCKED: &str = "Unlock Beebeeb to change this.";
pub const PREVIEWS_CLEAR_FAILED: &str = "Couldn't clear thumbnails and previews. Try again.";
pub const LIMIT_FAILED: &str = "Couldn't change the limit. Try again.";
/// Free up space ended and removed nothing: never said as a success.
pub const NOTHING_FREED: &str = concat!(
    "Nothing was freed. Files that are kept, open or not uploaded yet stay on ",
    beebeeb_engine::device_word!(),
    "."
);

/// What Free up space says once it ended: the bytes that left this PC, or that nothing did.
pub fn freed_words(bytes: u64) -> String {
    if bytes == 0 {
        return NOTHING_FREED.to_string();
    }
    format!(
        "Freed {} on {}",
        size_words(i64::try_from(bytes).unwrap_or(i64::MAX)),
        beebeeb_engine::device_word!()
    )
}
/// A press on a control this version does not draw: said, never done.
pub const METERED_FAILED: &str = "Couldn't change the setting. Try again.";
/// How far back the Bandwidth pane's traffic goes, and how long one of its buckets is.
const TRAFFIC_HOURS: i64 = 20;
const BUCKET_MINUTES: i64 = 20;

/// What the adapter asks of the engine handle. The app's is `Engine`; a test's is a state database in a folder of
/// its own.
pub trait DriveEngine: Send + Sync + 'static {
    /// The handle's view. Never waits.
    fn view(&self) -> SyncView;
    /// A Mac: Beebeeb's Finder location is set up and ready. `view().explorer` is Windows' fact (only its connect
    /// reports `Added`), so a Mac reads this instead (SYN-01). Never waits.
    fn finder_ready(&self) -> bool {
        false
    }
    /// Whose account is signed in (the stored email, else the user id the server named). Never waits.
    fn account(&self) -> Option<String>;
    /// Read the signed-in account's local state, through the engine's account-bound handle (task 2488). `Err`: it
    /// is not handed out, and why (nothing synced yet, another account's, the session changed, unreadable).
    fn local_state<T>(&self, read: impl FnOnce(&StateDb) -> T) -> Result<T, LocalStateRefused>;
    /// Used and quota bytes from Beebeeb. A network call: a worker's.
    fn storage_info(&self) -> Result<(i64, i64), String>;
    /// How many items the account's Trash holds, as Beebeeb counts them (`Engine::trash_count_for`). BLOCKS.
    fn trash_count(&self, session: SessionGeneration) -> Result<u64, String>;
    /// The bytes of the files in the account's Trash (`Engine::trash_listing`, the server's rows). `None`: not
    /// said; Storage keeps the item count then. BLOCKS.
    fn trash_bytes(&self, _session: SessionGeneration) -> Option<u64> {
        None
    }
    /// How many moves to or from Trash this engine made (never waits).
    fn trash_moves(&self) -> u64 {
        0
    }
    fn set_paused(&self, paused: bool) -> Result<(), String>;
    /// Sync anyway: lift the metered hold until the connection changes, and tick now. Never waits.
    fn sync_anyway(&self) {}
    /// Sync runs for this handle. May wait: a worker's.
    fn syncing(&self) -> bool;
    fn set_kept(&self, file_id: &str, kept: bool) -> Result<(), String>;
    /// Make every downloaded copy that is not kept online only again: the bytes freed.
    fn free_up_space(&self) -> Result<u64, String>;
    /// Bytes done so far on every running (upload, download), from the transfer board. Never waits.
    fn transfer_totals(&self) -> Option<(u64, u64)> {
        None
    }
    /// The settings file's limit on downloaded copies (0: no limit) and its "Show sync status on files".
    fn local_settings(&self) -> Result<(i64, bool), String>;
    /// The free space of the disk that holds the Beebeeb folder, in bytes (`None`: not known). The limit for
    /// downloaded files runs from 1 GB to this.
    fn sync_disk_free(&self) -> Option<u64> {
        None
    }
    /// The engine's session, which moves on at every sign-in, lock and sign-out (`Engine::session_turn`). Never
    /// waits.
    fn session(&self) -> SessionGeneration;
    /// This PC's transfer limits, from the settings file. A worker's.
    fn limits(&self) -> Result<TransferLimits, String>;
    /// WRITES the settings file: change the limits, under `session` and no other. A worker's.
    fn set_limits(&self, session: SessionGeneration, change: TransferLimitsChange) -> Result<TransferLimits, String>;
    /// Whether sync pauses on a metered network (the settings file's `metered`; none stored: it does not). A worker's.
    fn metered_pause(&self) -> Result<bool, String> {
        Err("not available".into())
    }
    /// WRITES the settings file: pause sync on metered networks or not, under `session` and no other. A worker's.
    fn set_metered_pause(&self, _session: SessionGeneration, _pause: bool) -> Result<(), String> {
        Err("not available".into())
    }
    /// Nothing is to be said about a Beebeeb that doesn't open at login (`Engine::start_off_told`). A worker's.
    fn start_off_told(&self) -> bool {
        true
    }
    /// WRITES the settings file: it was said, or chosen (`Engine::tell_start_off`). A worker's.
    fn tell_start_off(&self) {}
    /// Repair Beebeeb in File Explorer under `session`: sync stops and starts again, which registers the folder.
    /// BLOCKS: a worker's.
    fn repair_explorer(&self, session: SessionGeneration) -> Result<(), ExplorerChangeRefused>;
    /// Turn Beebeeb off in File Explorer under `session`; refused while changes wait to upload. BLOCKS.
    fn turn_off_explorer(&self, session: SessionGeneration) -> Result<(), ExplorerChangeRefused>;
    /// One step of the speed test under `session`. BLOCKS: a worker's.
    fn speed_step(
        &self,
        session: SessionGeneration,
        step: SpeedStep,
        progress: &(dyn Fn(u32, u32) + Sync),
    ) -> Result<SpeedFigure, AccountCallError>;
    /// Save the support bundle under `session` (already redacted by the engine), with what the window adds to it: the
    /// build, the system, Finder's state and the tail of the log (`host`). BLOCKS: a worker's.
    fn export_bundle(&self, session: SessionGeneration, host: &HostFacts) -> Result<SavedBundle, BundleRefused>;
    /// The preview store's figures FOR `session`: what it holds and its cap, in bytes (`None`: it does not answer).
    /// A worker's.
    fn preview_store_usage(&self, _session: SessionGeneration) -> Option<(u64, u64)> {
        None
    }
    /// The cap range this PC allows (bytes): 1 GB to half the free space.
    fn preview_cap_range(&self) -> (u64, u64) {
        (1_000_000_000, u64::MAX)
    }
    /// WRITES: set the store's cap under `session` (the store trims at once). A worker's.
    fn set_preview_cap(&self, _session: SessionGeneration, _cap_bytes: u64) -> Result<(), String> {
        Err("not available".into())
    }
    /// WRITES: empty the store under `session` (the previews kept on the server stay). A worker's.
    fn clear_previews(&self, _session: SessionGeneration) -> Result<(), String> {
        Err("not available".into())
    }
}

impl<C: CredentialStores> DriveEngine for Engine<C> {
    fn view(&self) -> SyncView {
        Engine::view(self)
    }
    fn finder_ready(&self) -> bool {
        cfg!(target_os = "macos") && super::finder_setup::is_ready()
    }
    fn account(&self) -> Option<String> {
        self.account_email().or_else(|| self.user_id())
    }
    fn local_state<T>(&self, read: impl FnOnce(&StateDb) -> T) -> Result<T, LocalStateRefused> {
        Engine::local_state(self).and_then(|state| state.with(read))
    }
    fn transfer_totals(&self) -> Option<(u64, u64)> {
        Engine::transfer_totals(self)
    }
    fn trash_count(&self, session: SessionGeneration) -> Result<u64, String> {
        self.trash_count_for(session).map_err(|e| e.words().to_string())
    }
    fn trash_bytes(&self, session: SessionGeneration) -> Option<u64> {
        let listing = self.trash_listing().ok().filter(|l| l.session == session)?;
        Some(listing.items.iter().map(|i| i.size_bytes.max(0) as u64).sum())
    }
    fn trash_moves(&self) -> u64 {
        Engine::trash_moves(self)
    }
    fn storage_info(&self) -> Result<(i64, i64), String> {
        Engine::storage_info(self).map_err(|e| e.words().to_string())
    }
    fn set_paused(&self, paused: bool) -> Result<(), String> {
        if paused { self.pause() } else { self.resume() }
    }
    fn sync_anyway(&self) {
        super::sync_anyway_now(self);
    }
    fn syncing(&self) -> bool {
        self.is_syncing()
    }
    fn start_off_told(&self) -> bool {
        Engine::start_off_told(self)
    }
    fn tell_start_off(&self) {
        // Not written: it is said once more at the next start.
        let _ = Engine::tell_start_off(self);
    }
    fn set_kept(&self, file_id: &str, kept: bool) -> Result<(), String> {
        Engine::set_kept(self, file_id, kept)
    }
    fn free_up_space(&self) -> Result<u64, String> {
        // The engine's own, in the signed-in account's local state (the account-bound handle, task 2488).
        Engine::free_up_space(self)
    }
    fn local_settings(&self) -> Result<(i64, bool), String> {
        let config = DesktopConfig::load_for(crate::shell::identity::engine_identity())?;
        Ok((config.local_cache_limit_bytes, config.sync_overlays.unwrap_or(true)))
    }
    fn sync_disk_free(&self) -> Option<u64> {
        let root = self.sync_root().ok()?;
        // The folder may not be made yet: the nearest folder above it that is lies on the same disk.
        root.ancestors()
            .find_map(beebeeb_engine::preview_store::disk_space)
            .map(|(_, free)| free)
    }
    fn session(&self) -> SessionGeneration {
        self.session_turn()
    }
    fn limits(&self) -> Result<TransferLimits, String> {
        self.transfer_limits().map_err(|error| error.words().to_string())
    }
    fn set_limits(&self, session: SessionGeneration, change: TransferLimitsChange) -> Result<TransferLimits, String> {
        self.set_transfer_limits_for(session, change)
            .map_err(|error| error.words().to_string())
    }
    fn metered_pause(&self) -> Result<bool, String> {
        let config = DesktopConfig::load_for(crate::shell::identity::engine_identity())?;
        Ok(config.metered == Some(true))
    }
    fn set_metered_pause(&self, session: SessionGeneration, pause: bool) -> Result<(), String> {
        if self.session_turn() != session {
            return Err("the session moved on".into());
        }
        let path = DesktopConfig::path_for(crate::shell::identity::engine_identity())?;
        DesktopConfig::update_at(&path, |config| {
            let changed = config.metered != Some(pause);
            config.metered = Some(pause);
            (changed, ())
        })
    }
    fn repair_explorer(&self, session: SessionGeneration) -> Result<(), ExplorerChangeRefused> {
        Engine::repair_explorer_for(self, session)
    }
    fn turn_off_explorer(&self, session: SessionGeneration) -> Result<(), ExplorerChangeRefused> {
        Engine::turn_off_explorer_for(self, session)
    }
    fn speed_step(
        &self,
        session: SessionGeneration,
        step: SpeedStep,
        progress: &(dyn Fn(u32, u32) + Sync),
    ) -> Result<SpeedFigure, AccountCallError> {
        Engine::speed_step_for(self, session, step, progress)
    }
    fn export_bundle(&self, session: SessionGeneration, host: &HostFacts) -> Result<SavedBundle, BundleRefused> {
        Engine::export_support_bundle_for(self, session, host)
    }
    fn preview_store_usage(&self, session: SessionGeneration) -> Option<(u64, u64)> {
        self.preview_store_usage_for(session).map(|u| (u.bytes, u.cap_bytes))
    }
    fn preview_cap_range(&self) -> (u64, u64) {
        // The state folder sits in the home folder's volume.
        let free = std::env::var_os("HOME")
            .and_then(|home| beebeeb_engine::preview_store::disk_space(std::path::Path::new(&home)))
            .map(|(_, free)| free);
        beebeeb_engine::preview_store::cap_range(free)
    }
    fn set_preview_cap(&self, session: SessionGeneration, cap_bytes: u64) -> Result<(), String> {
        // The background fill may have ended at the old cap: it looks again.
        super::thumbs::prefetch::forget_finished();
        self.set_preview_store_cap_for(session, cap_bytes)
            .map(|_| ())
            .map_err(|e| format!("{e:?}"))
    }
    fn clear_previews(&self, session: SessionGeneration) -> Result<(), String> {
        // What a finished pass found stored is gone: the fill starts again at the next library read.
        super::thumbs::prefetch::forget_finished();
        self.clear_preview_store_for(session);
        Ok(())
    }
}

/// What the preview store holds and allows, as last read (bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
struct PreviewFigures {
    used: u64,
    cap: u64,
    low: u64,
    high: u64,
}

fn read_previews<E: DriveEngine>(engine: &E, session: SessionGeneration) -> Option<PreviewFigures> {
    let (used, cap) = engine.preview_store_usage(session)?;
    let (low, high) = engine.preview_cap_range();
    Some(PreviewFigures { used, cap, low, high })
}

/// The stored limit on downloaded copies in whole GB (the pane's unit, as the engine stores `gb * 10^9`); 0: none.
fn limit_gb(bytes: i64) -> u32 {
    u32::try_from(bytes.max(0) / 1_000_000_000).unwrap_or(u32::MAX)
}

/// Where the slider for downloaded files stops when the disk's free space is not known.
const UNKNOWN_FREE_GB: u32 = 100;

/// The limit for downloaded files (A-win-sync-limit): `gb` 0 is no limit. The slider runs from 1 GB to the free space
/// of the disk that holds the Beebeeb folder (a stored limit above it widens the range so its knob stands on it),
/// never a range of one point. What it says: what is used now and what is free.
fn download_limit(limit_bytes: i64, downloaded: i64, free: Option<u64>) -> Limit {
    let gb = limit_gb(limit_bytes);
    let free_gb = free.map(|f| u32::try_from(f / 1_000_000_000).unwrap_or(u32::MAX));
    let min_gb = 1;
    let max_gb = free_gb.unwrap_or(UNKNOWN_FREE_GB.max(gb)).max(gb).max(min_gb + 1);
    let at = if gb == 0 {
        0.0
    } else {
        (gb.saturating_sub(min_gb) as f32 / (max_gb - min_gb) as f32).clamp(0.0, 1.0)
    };
    let free_part = free.map_or_else(String::new, |f| {
        format!(
            ", {} free on {}",
            size_words(i64::try_from(f).unwrap_or(i64::MAX)),
            beebeeb_engine::device_word!()
        )
    });
    let says = format!(
        "Using {} now{free_part}. Files you open are kept here so they open faster. Over the limit, the oldest are \
         removed.",
        size_words(downloaded)
    );
    Limit { gb, min_gb, max_gb, at, says }
}

/// What this PC holds, as last read.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct OnThisPc {
    downloaded: i64,
    kept_items: usize,
    kept_bytes: i64,
    limit_bytes: i64,
    status_on_files: bool,
    /// Unix seconds of the newest change in this PC's history (`None`: none yet), for the Sync card's line.
    last_change: Option<i64>,
    /// The free space of the disk that holds the Beebeeb folder (`None`: not known): the limit slider's top.
    disk_free: Option<u64>,
}

enum Ask {
    /// The local sizes, the settings beside them and the last change: Sync, Storage and Bandwidth show them.
    Sizes,
    /// The folder tree, for Keep on this PC alone: it reads every row of the file list.
    Tree,
    /// The account's use and its quota alone: Storage's bar, ahead of the insights' walk of the file list.
    Usage,
    Insights,
    /// The Trash's item count, for Storage.
    Trash,
    Pause(bool),
    /// Whether Beebeeb opens at login, alone: General shows nothing else of this PC.
    AtLogin,
    OpenAtLogin(bool),
    /// Whether the line that Beebeeb doesn't open at login is to be said.
    StartNote,
    /// That line was on screen, or was closed: it is not said again.
    StartTold,
    /// "Turn on" in that line.
    StartOn,
    FreeUp,
    /// The preview store's figures, for Storage's Thumbnails and previews row.
    Previews,
    /// Set the preview store's cap (bytes), then read it again.
    PreviewCap(u64),
    /// Empty the preview store, then read it again.
    PreviewClear,
    Keep(Vec<String>, Vec<String>),
    /// The Bandwidth pane's limits and traffic.
    Bandwidth,
    /// Change this PC's transfer limits.
    Limits(TransferLimitsChange),
    /// Pause sync on metered networks (`true`) or not.
    Metered(bool),
    /// Repair, and turn off, Beebeeb in File Explorer.
    Repair,
    TurnOff,
    /// Save the support bundle (with a crash record attached, when there is one) and hand it to the OS.
    Export(Option<crate::log_file::crash::CrashRecord>),
}

/// One job: what is asked, for whose account, under which engine session (as the window's thread read it when it
/// was asked: the session of the press), in which generation.
struct Job {
    ask: Ask,
    account: String,
    session: SessionGeneration,
    generation: u64,
    /// Which job of the source this is, counted from 1: its answers carry it ([`Pressed`]).
    number: u64,
    /// When it was asked: the worker says how long it waited behind the jobs before it.
    asked: Instant,
}

/// The job of the last press on each control that shows the person's choice before it is stored: an answer that was asked
/// for before that press is not drawn over it. The press's own answer follows, with what is stored.
#[derive(Clone, Copy, Default)]
struct Pressed {
    at_login: u64,
    metered: u64,
    limits: u64,
    previews: u64,
    keep: u64,
    downloaded: u64,
}

/// What the figures' worker holds between its jobs, each for the generation it was read in: a figure asked twice for one
/// page is read once. Figures alone: no name and no id.
#[derive(Default)]
struct Held {
    usage: Option<(u64, Instant, (i64, i64))>,
    trash: Option<TrashHeld>,
}

/// The Trash's size as last listed, with what must be the same for it to be said again.
struct TrashHeld {
    generation: u64,
    moves: u64,
    count: u64,
    bytes: u64,
    at: Instant,
}

enum Answer {
    /// The limits the settings file holds, and the traffic of the last 20 hours (`None`: the local state did not
    /// hand it out). `None`: the limits could not be read.
    Bandwidth(Option<(TransferLimits, Option<History>)>),
    /// Whether sync pauses on a metered network, as the settings file holds it (`None`: not readable).
    Metered(Option<bool>),
    OnThisPc(Option<OnThisPc>),
    /// The preview store's figures (`None`: it does not answer).
    Previews(Option<PreviewFigures>),
    OpenAtLogin(Option<bool>),
    /// The line that Beebeeb doesn't open at login, or why turning it on did not work (`None`: nothing to say).
    StartNote(Option<&'static str>),
    Keep(Keep),
    Insights(Insights, Option<(i64, i64)>),
    /// The account's use and quota, read alone (`Err`: Beebeeb did not say, and why).
    Usage(Result<(i64, i64), String>),
    /// The Trash's item count (`Err`: Beebeeb did not say, and why) and its bytes.
    Trash(Result<u64, String>, Option<u64>),
    /// A change that did not happen, in words the window says (P2-6).
    Refused(&'static str),
    /// Free up space ended: the bytes it removed from this PC.
    Freed(u64),
    /// Where a repair ended.
    Repaired(Repair),
    /// Where the speed test stands.
    Speed(SpeedTest),
    /// Where the last export ended.
    Bundle(Bundle),
    /// The job is over, whichever way it ended: its last answer.
    Done,
}

/// A worker's answer: the generation it was asked in, its job's number (0: the speed test's, which is no job) and the
/// account it is for (`None`: the account that asked was no longer signed in with the vault open when the work ended).
struct Tagged {
    generation: u64,
    number: u64,
    whose: Option<String>,
    answer: Answer,
}

/// The line that Beebeeb doesn't open at login: asked once in a run of the app, then what it says.
enum StartNote {
    NotAsked,
    Asked,
    Known(Option<&'static str>),
}

/// Drive's settings panes on the real engine. See the module's doc.
pub struct EngineDriveSettings<E: DriveEngine> {
    engine: Arc<E>,
    platform: Arc<dyn Platform>,
    /// The three workers' queues: the changes and the reads of this PC, the account's figures, and the folder tree for
    /// Choose folders alone.
    jobs: [Option<mpsc::Sender<Job>>; 3],
    /// How many jobs were sent: the number of the last one.
    sent: u64,
    pressed: Pressed,
    /// Pause or Resume was pressed and is not through yet: what was asked, and its job.
    pausing: Option<(bool, u64)>,
    pending: Arc<AtomicUsize>,
    answers: mpsc::Sender<Tagged>,
    inbox: mpsc::Receiver<Tagged>,
    on_pc: Option<OnThisPc>,
    open_at_login: Option<bool>,
    start_note: StartNote,
    /// The mark was sent to the settings file in this run.
    start_told: bool,
    usage: Option<(i64, i64)>,
    /// The Trash's item count as Beebeeb last said it (`None`: not read, or not said).
    trash: Option<u64>,
    /// The bytes of the files in the Trash as the server listed them (`None`: not read, or not said).
    trash_bytes: Option<u64>,
    /// The last read of the use, and of the Trash's count, found no way to Beebeeb: asked again once it was reached
    /// (`ask_again`).
    usage_unreached: bool,
    trash_unreached: bool,
    /// The Bandwidth pane's limits and traffic, as last read (`None`: not read yet, or not readable).
    bandwidth: Option<(TransferLimits, Option<History>)>,
    /// The settings file's "pause on metered networks"; none until read.
    metered_pause: Option<bool>,
    /// Win-20c: the files of unknown content Free up space checks before it frees them, as last drawn.
    checking_before_freeing: usize,
    /// The engine's newest transfer rate (up, down bytes per second); none until read, and while nothing is
    /// recorded or the sample is old. Sampled only while Bandwidth is shown.
    rate: Option<(u64, u64)>,
    rate_at: Option<Instant>,
    /// The board's last totals and when they were read: the next read's difference is the live rate.
    totals: Option<(Instant, u64, u64)>,
    /// App activity's own reads of the board (the same totals Bandwidth's "Right now" takes, kept apart so the two panes do not
    /// share a baseline).
    activity_totals: Option<(Instant, u64, u64)>,
    insights: Insights,
    keep: Keep,
    /// When insights were last answered: `opened(Insights)` re-asks when this is older than [`INSIGHTS_FRESH_FOR`].
    insights_at: Option<Instant>,
    /// Whether an insights read is out: no second one is asked.
    insights_reading: bool,
    /// A sync ended since the insights were asked for: what is held is from before it.
    insights_old: bool,
    /// The (gate, account) the last pump saw: a change drops everything held and starts a new generation.
    seen: (GateState, Option<String>),
    generation: u64,
    /// What `insights()` lends while what is held is not the signed-in account's.
    locked: Insights,
    loading: Insights,
    /// A refused change: the window's toast says it once.
    toast: Option<&'static str>,
    /// Words built from figures (what Free up space freed): the window says them once.
    said: Option<String>,
    /// The engine's last report of itself: a sync that ended (it leaves Syncing) works the figures out again.
    reported: Option<beebeeb_engine::engine_status::State>,
    /// Where a repair of File Explorer stands.
    repair: Repair,
    /// Where the speed test stands (nothing until pressed).
    speed: SpeedTest,
    /// Where the last support-bundle export ended.
    bundle: Bundle,
    /// The OS's hand-offs of an exported bundle.
    os: Os,
    /// The pane last opened: read again for the new account after a change of gate or account.
    open: Option<Pane>,
    /// The window is on screen (not closed to the tray), and what the open pane shows is asked when it is again.
    shown: bool,
    shown_due: bool,
    /// Diagnostics > App activity: sampled only while that pane is shown (`app_activity`).
    activity: app_activity::AppActivity,
    /// When the local sizes were last answered, the job of the read that is out, and whether a sync ended since it was
    /// asked for.
    sizes_at: Option<Instant>,
    sizes_out: Option<u64>,
    sizes_old: bool,
    /// The same of the folder tree, and whether one landed since the window last asked ([`DriveSettings::keep_landed`]).
    tree_at: Option<Instant>,
    tree_out: Option<u64>,
    tree_old: bool,
    tree_landed: bool,
    /// The job of the Apply that is not through yet.
    keep_out: Option<u64>,
    /// The dialog opened while an Apply was not through: read the tree when it is.
    tree_wanted: bool,
    /// The preview store's figures as last read (`None`: not read, or the store does not answer).
    previews_fig: Option<PreviewFigures>,
    /// Thumbnails and previews (`drive_previews`): off until the app's start hands it the engine.
    previews: super::drive_previews::PreviewsHost,
    /// "Make missing thumbnails" (`thumb_repair`): none until the app's start hands it the engine.
    thumb_repair: Option<super::thumb_repair::ThumbRepair>,
}

/// The Sync row while the engine holds sync on a metered connection (DW-0746e).
pub(crate) const METERED_WORDS: &str = "Paused: metered connection";

impl<E: DriveEngine> EngineDriveSettings<E> {
    /// The live rate: the transfer board's bytes done now against the last read (up, down per second); while the board
    /// holds nothing, the recorder's newest sample.
    fn live_rate(&mut self, now: Instant) -> Option<(u64, u64)> {
        let totals = self.engine.transfer_totals();
        let last = self.totals.take();
        let Some((up, down)) = totals else { return read_rate(&*self.engine) };
        self.totals = Some((now, up, down));
        match last {
            Some((at, last_up, last_down)) if now > at => {
                let secs = (now - at).as_secs_f64();
                let per_s = |new: u64, old: u64| (new.saturating_sub(old) as f64 / secs) as u64;
                Some((per_s(up, last_up), per_s(down, last_down)))
            }
            // The first read has nothing to compare with.
            _ => self.rate,
        }
    }

    /// One App activity tick at `now` (the pump's clock, handed in so a test holds it): a sample when one is due.
    fn activity_tick(&mut self, now: Instant) -> bool {
        let engine = &self.engine;
        let totals = &mut self.activity_totals;
        // The live rate, as Bandwidth takes it: what the transfer board's running transfers moved since the last sample.
        // (The heartbeat's 20-second sample in state.db is only the fallback: it is an average of a window that may have
        // been quiet, and is absent when this PC could not register a sync session.)
        let rates = || {
            let board = engine.transfer_totals();
            let last = totals.take();
            let Some((up, down)) = board else {
                return read_rate(&**engine).unwrap_or((0, 0));
            };
            *totals = Some((now, up, down));
            match last {
                Some((at, last_up, last_down)) if now > at => {
                    let secs = (now - at).as_secs_f64();
                    let per_s = |new: u64, old: u64| (new.saturating_sub(old) as f64 / secs) as u64;
                    (per_s(up, last_up), per_s(down, last_down))
                }
                _ => (0, 0),
            }
        };
        self.activity.tick(now, rates)
    }

    /// One look at the live rate at `now`, while Bandwidth is shown: read when the last read is [`RATE_EVERY`] old
    /// (or there is none), over the time since that read. `now` is the pump's clock, handed in so a test holds it.
    /// `true`: the rate drawn changed.
    fn pump_rate(&mut self, now: Instant) -> bool {
        if self.rate_at.is_some_and(|at| now.saturating_duration_since(at) < RATE_EVERY) {
            return false;
        }
        self.rate_at = Some(now);
        let rate = self.live_rate(now);
        let changed = rate != self.rate;
        self.rate = rate;
        changed
    }

    /// The Sync card's line ("Up to date · last change 2 min ago") when the engine reports up to date, else `None`.
    fn up_to_date_line(&self) -> Option<String> {
        let view = self.engine.view();
        let on_pc = self.on_pc.filter(|_| self.mine());
        let line = super::sync::sync_line(&view, on_pc.and_then(|p| p.last_change), chrono::Local::now());
        line.starts_with(crate::ui::status_line::UP_TO_DATE).then_some(line)
    }

    /// `base` with "Right now" filled from the engine's transfer rate and its metered hold.
    fn live(&self, mut base: Bandwidth) -> Bandwidth {
        let waiting = beebeeb_engine::power::current() == Some(beebeeb_engine::power::PausedFor::Metered);
        (base.now, base.upload, base.download) = live_flows(self.rate, waiting, self.up_to_date_line());
        base.waiting_metered = waiting;
        base
    }

    /// The source of the running app. Starts nothing: a pane reads when it opens.
    pub fn new(engine: Arc<E>, platform: Arc<dyn Platform>) -> Self {
        let (answers, inbox) = mpsc::channel();
        let view = engine.view();
        let (gate, reported) = (view.gate, view.reported);
        let account = engine.account();
        let source = Self {
            engine,
            platform,
            jobs: [None, None, None],
            sent: 0,
            pressed: Pressed::default(),
            pausing: None,
            pending: Arc::default(),
            answers,
            inbox,
            on_pc: None,
            open_at_login: None,
            start_note: StartNote::NotAsked,
            start_told: false,
            usage: None,
            trash: None,
            trash_bytes: None,
            usage_unreached: false,
            trash_unreached: false,
            bandwidth: None,
            metered_pause: None,
            checking_before_freeing: 0,
            rate: None,
            rate_at: None,
            totals: None,
            activity_totals: None,
            insights: Insights::Loading,
            keep: Keep::Failed,
            insights_at: None,
            insights_reading: false,
            insights_old: false,
            seen: (gate, account),
            generation: 0,
            locked: Insights::Failed(INSIGHTS_LOCKED.into()),
            loading: Insights::Loading,
            toast: None,
            said: None,
            reported,
            repair: Repair::Idle,
            speed: SpeedTest::Idle,
            bundle: Bundle::None,
            os: Os::real(),
            open: None,
            shown: true,
            shown_due: false,
            activity: app_activity::AppActivity::new(),
            sizes_at: None,
            sizes_out: None,
            sizes_old: false,
            tree_at: None,
            tree_out: None,
            tree_old: false,
            tree_landed: false,
            keep_out: None,
            tree_wanted: false,
            previews_fig: None,
            previews: super::drive_previews::PreviewsHost::off(),
            thumb_repair: None,
        };
        // Nothing is read here: a pane reads when it opens (`opened`), and the first `pump` with the vault open asks
        // whether Beebeeb opens at login.
        source
    }

    /// "Make missing thumbnails" on the engine (the app's start).
    pub fn with_thumb_repair(mut self, repair: super::thumb_repair::ThumbRepair) -> Self {
        self.thumb_repair = Some(repair);
        self
    }

    /// Thumbnails and previews on the engine (the app's start; a test's fake).
    pub fn with_previews(mut self, previews: super::drive_previews::PreviewsHost) -> Self {
        self.previews = previews;
        self
    }

    /// Test builds: the OS's hand-offs of an exported bundle are `os`'s.
    #[cfg(test)]
    pub(crate) fn with_os(mut self, os: Os) -> Self {
        self.os = os;
        self
    }

    /// The local sizes and the settings beside them: asked when they are not held or are old, never twice.
    fn ask_sizes(&mut self) {
        let fresh =
            !self.sizes_old && self.sizes_at.is_some_and(|at| at.elapsed() < INSIGHTS_FRESH_FOR) && self.mine();
        if !fresh {
            self.read_sizes_again();
        }
    }

    fn read_sizes_again(&mut self) {
        if self.sizes_out.is_none() && self.send(Ask::Sizes) {
            self.sizes_out = Some(self.sent);
            self.sizes_old = false;
        }
    }

    /// An Apply that is not through stands in another queue: the tree is read after it (`job_over`), never beside it.
    fn read_tree_again(&mut self) {
        if self.keep_out.is_some() {
            self.tree_wanted = true;
            return;
        }
        if self.tree_out.is_none() && self.send(Ask::Tree) {
            self.tree_out = Some(self.sent);
            self.tree_old = false;
        }
    }

    /// Send `ask` for the account the window sees now. Nothing is sent while no one is signed in with the vault open.
    fn send(&mut self, ask: Ask) -> bool {
        let (GateState::Ready, Some(account)) = self.seen.clone() else {
            return false;
        };
        // Asked now, whoever asks: the retry round (`ask_again`) does not ask it a second time.
        match &ask {
            Ask::Usage => self.usage_unreached = false,
            Ask::Trash => self.trash_unreached = false,
            _ => {}
        }
        // What waits for Beebeeb or walks the file list has a worker of its own, and so has the folder tree.
        let (worker, name) = match &ask {
            Ask::Usage | Ask::Insights | Ask::Trash => (1, "drive-settings-figures"),
            Ask::Tree => (2, "drive-settings-tree"),
            _ => (0, "drive-settings"),
        };
        if self.jobs[worker].is_none() {
            let (tx, rx) = mpsc::channel::<Job>();
            let (engine, platform, answers, pending, os) = (
                self.engine.clone(),
                self.platform.clone(),
                self.answers.clone(),
                self.pending.clone(),
                self.os,
            );
            let started = std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    let mut held = Held::default();
                    // Ends when the source is dropped (its sender with it).
                    for job in rx {
                        let (generation, number) = (job.generation, job.number);
                        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            run(&*engine, &*platform, os, &answers, job, &mut held)
                        }));
                        if done.is_err() {
                            log("drive settings: a read or a change ended early");
                        }
                        let _ = answers.send(Tagged {
                            generation,
                            number,
                            whose: None,
                            answer: Answer::Done,
                        });
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            match started {
                Ok(_) => self.jobs[worker] = Some(tx),
                Err(_) => {
                    log("drive settings: could not start its worker");
                    return false;
                }
            }
        }
        self.pending.fetch_add(1, Ordering::SeqCst);
        self.sent += 1;
        let job = Job {
            ask,
            account,
            // The session of the press: read here, on the window's thread, before any worker runs.
            session: self.engine.session(),
            generation: self.generation,
            number: self.sent,
            asked: Instant::now(),
        };
        let sent = self.jobs[worker].as_ref().is_some_and(|tx| tx.send(job).is_ok());
        if !sent {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
        sent
    }

    /// A press of an export: the page and the dialog say "saving" at once, so an earlier export's file is never
    /// drawn as this one's. One that cannot be asked (no one signed in with the vault open) ends as a failure, said in
    /// words.
    fn export(&mut self, crash: Option<crate::log_file::crash::CrashRecord>) {
        if self.mine() && self.send(Ask::Export(crash)) {
            self.bundle = Bundle::Saving;
        } else {
            self.bundle = Bundle::Failed(BundleRefused::NotSignedIn.words().to_string());
            self.toast = Some(CHANGE_LOCKED);
        }
    }

    /// Send a change the person asked for; one that cannot be asked (no one signed in with the vault open) is said.
    /// `true`: it is under way, as job [`Self::sent`].
    fn change(&mut self, ask: Ask) -> bool {
        let sent = self.mine() && self.send(ask);
        if !sent {
            self.toast = Some(CHANGE_LOCKED);
        }
        sent
    }

    fn unlocked(&self) -> bool {
        self.engine.view().gate == GateState::Ready
    }

    /// Whether what the window holds may be handed out: the vault is open, and the signed-in account is the one the
    /// last `pump` saw (what is held was read for that account, or is nothing). Asked on every reader, so nothing of
    /// an account that left is drawn even before the next `pump` drops it.
    fn mine(&self) -> bool {
        if self.seen.0 != GateState::Ready || !self.unlocked() {
            return false;
        }
        let account = self.engine.account();
        account.is_some() && account == self.seen.1
    }

    /// Storage's rows by type: the insights' kinds as the account's use, largest first, only once they were read
    /// for this account. Nothing is invented: no insights, no rows.
    fn use_kinds(&self, mine: bool) -> Vec<(UseKind, &'static str, String)> {
        let Insights::Ready(data) = &self.insights else {
            return Vec::new();
        };
        if !mine || self.insights_at.is_none() {
            return Vec::new();
        }
        use_rows(&data.kinds)
    }

    /// The account's use and quota alone, for Storage's bar: asked only while none is held or a sync ended since, so
    /// the bar does not wait for the insights' walk of the file list.
    fn ask_usage(&mut self) {
        if self.usage.is_none() || self.insights_old {
            self.send(Ask::Usage);
        }
    }

    /// What `pane` shows of the account and of this PC, asked when it is not held or is old; nothing for a pane that
    /// shows none of it. What is held stays drawn until the new figures land.
    fn ask_shown(&mut self, pane: Pane) {
        // Storage shows the account's use (asked first and alone: its bar draws on that), the Trash's count, then the
        // kinds (the insights' read).
        if pane == Pane::Storage {
            self.ask_usage();
            self.send(Ask::Trash);
        }
        if matches!(pane, Pane::Storage | Pane::Previews) {
            self.send(Ask::Previews);
        }
        if matches!(pane, Pane::Insights | Pane::Storage) {
            let fresh = !self.insights_old
                && self.insights_at.is_some_and(|at| at.elapsed() < INSIGHTS_FRESH_FOR)
                && self.mine();
            if !fresh {
                self.ask_insights();
            }
        }
        // The local sizes: Sync and Storage show them; Bandwidth's status line says the last change.
        if matches!(pane, Pane::Sync | Pane::Storage | Pane::Bandwidth) {
            self.ask_sizes();
        }
    }

    /// [`Self::ask_shown`] for the open pane, now or (the window is closed to the tray) when it is on screen again.
    fn ask_open_pane(&mut self) {
        self.shown_due = !self.shown;
        if self.shown
            && let Some(pane) = self.open
        {
            self.ask_shown(pane);
        }
    }

    fn ask_insights(&mut self) {
        if !self.insights_reading {
            self.insights_reading = self.send(Ask::Insights);
            self.insights_old &= !self.insights_reading;
            if !self.insights_reading {
                self.insights = Insights::Failed(INSIGHTS_LOCKED.into());
            }
        }
    }
}

/// The read got no answer from Beebeeb (`AccountCallError::asks_again`, by the engine's word for it), as against an
/// answer that said no.
fn no_way<T>(read: &Result<T, String>) -> bool {
    use AccountCallError::{NotSignedIn, Offline, Unavailable};
    matches!(read, Err(said) if [NotSignedIn, Offline, Unavailable].iter().any(|kind| said == kind.words()))
}

/// The Mac's row for a kind the insights name (`reads::kind_name`): each kind its own glyph and title. Only the true
/// rest ("Other", and a name this version does not know) is "Other files".
fn use_row(name: &str) -> (UseKind, &'static str) {
    match name {
        "Media" => (UseKind::Photos, "Photos and media"),
        "Documents" => (UseKind::Files, "Documents"),
        _ => (UseKind::Files, "Other files"),
    }
}

/// Bytes in a size as `size_words` writes it ("234.4 MB", "940 B"); 0 when it is not one.
fn words_bytes(words: &str) -> f64 {
    let mut parts = words.split_whitespace();
    let (Some(n), Some(unit)) = (parts.next(), parts.next()) else {
        return 0.0;
    };
    let scale = match unit {
        "TB" => 1e12,
        "GB" => 1e9,
        "MB" => 1e6,
        "KB" => 1e3,
        "B" => 1.0,
        _ => return 0.0,
    };
    n.replace(',', "").parse::<f64>().unwrap_or(0.0) * scale
}

/// Storage's rows from the insights' kinds, in their order (largest first), each with its size. Kinds that share a
/// row (Documents and Other files are both "Files") are one row with the SUM of their sizes.
fn use_rows(kinds: &[KindShare]) -> Vec<(UseKind, &'static str, String)> {
    let mut rows: Vec<(UseKind, &'static str, String)> = Vec::new();
    let mut bytes: Vec<f64> = Vec::new();
    let mut merged: Vec<u32> = Vec::new();
    for k in kinds {
        let (kind, title) = use_row(&k.name);
        let size = k.says.split(" \u{b7} ").next().unwrap_or_default().to_string();
        match rows.iter().position(|(drawn, _, _)| *drawn == kind) {
            Some(i) => {
                bytes[i] += words_bytes(&size);
                merged[i] += 1;
            }
            None => {
                bytes.push(words_bytes(&size));
                merged.push(1);
                rows.push((kind, title, size));
            }
        }
    }
    for (i, row) in rows.iter_mut().enumerate() {
        if merged[i] > 1 {
            row.2 = size_words(bytes[i].round() as i64);
        }
    }
    rows
}

impl<E: DriveEngine> EngineDriveSettings<E> {
    /// The speed test, on a thread of its own: three steps, each reported as it starts and as it moves, then the
    /// result or the step that failed. Under the session of the press, for the account the window sees, in this
    /// generation (each answer carries them like every other).
    fn start_speed_test(&mut self) -> bool {
        let (GateState::Ready, Some(account)) = self.seen.clone() else {
            return false;
        };
        let (engine, answers, pending) = (self.engine.clone(), self.answers.clone(), self.pending.clone());
        let (session, generation) = (self.engine.session(), self.generation);
        pending.fetch_add(1, Ordering::SeqCst);
        let started = std::thread::Builder::new().name("speed-test".into()).spawn({
            let pending = pending.clone();
            move || {
                let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_speed_test(&*engine, &answers, &account, session, generation)
                }));
                if ended.is_err() {
                    log("drive settings: the speed test ended early");
                }
                pending.fetch_sub(1, Ordering::SeqCst);
            }
        });
        if started.is_err() {
            pending.fetch_sub(1, Ordering::SeqCst);
            log("drive settings: could not start the speed test");
        }
        started.is_ok()
    }
}

/// The speed test's three steps. Every report says whose it is, checked at the moment it is sent.
fn run_speed_test<E: DriveEngine>(
    engine: &E,
    answers: &mpsc::Sender<Tagged>,
    account: &str,
    session: SessionGeneration,
    generation: u64,
) {
    let report = |test: SpeedTest| {
        let _ = answers.send(Tagged {
            generation,
            number: 0,
            whose: still_for(engine, account).then(|| account.to_string()),
            answer: Answer::Speed(test),
        });
    };
    let mut steps: Vec<Step> = Vec::new();
    let mut moved = 0u64;
    for (at, step) in tools::STEPS.into_iter().enumerate() {
        let before = steps.clone();
        report(tools::running(&before, at, 0, tools::parts(step)));
        let progress = |done: u32, of: u32| report(tools::running(&before, at, done, of));
        match engine.speed_step(session, step, &progress) {
            Ok(figure) => {
                if let SpeedFigure::Throughput { bytes, .. } = figure {
                    moved += bytes;
                }
                steps.push(tools::done(figure));
            }
            Err(why) => {
                log("drive settings: a speed test step did not finish");
                return report(SpeedTest::Failed(tools::step_failed(step, why)));
            }
        }
    }
    let Ok(done) = <[Step; 3]>::try_from(steps) else {
        return;
    };
    report(tools::finished(done, moved));
}

/// The account `job` was asked for is still the signed-in one, with the vault open.
fn still_for<E: DriveEngine>(engine: &E, account: &str) -> bool {
    engine.view().gate == GateState::Ready && engine.account().as_deref() == Some(account)
}

/// One job, on the worker. A change runs only while the account that asked is still signed in with the vault open,
/// and is followed by the read it changes. Every answer says the generation it was asked in and, checked after the
/// work, whose it is. `held` is what this worker keeps between its jobs.
fn run<E: DriveEngine>(
    engine: &E,
    platform: &dyn Platform,
    os: Os,
    answers: &mpsc::Sender<Tagged>,
    job: Job,
    held: &mut Held,
) {
    let Job {
        ask,
        account,
        session,
        generation,
        number,
        asked,
    } = job;
    let waited = asked.elapsed();
    let send = |answer| {
        let whose = still_for(engine, &account).then(|| account.clone());
        let _ = answers.send(Tagged {
            generation,
            number,
            whose,
            answer,
        });
    };
    let refuse = |words| send(Answer::Refused(words));
    let reads = matches!(
        ask,
        Ask::Tree
            | Ask::Sizes
            | Ask::Usage
            | Ask::Insights
            | Ask::Trash
            | Ask::AtLogin
            | Ask::Bandwidth
            | Ask::Previews
            // Nobody's press: nothing about them is refused in words.
            | Ask::StartNote
            | Ask::StartTold
            // A press for this computer, not for an account: it counts also when a lock came right after it.
            | Ask::StartOn
    );
    if !reads && !still_for(engine, &account) {
        // The account that asked has left, or the vault is locked: nothing is changed for whoever is here now.
        log("drive settings: a change was not made (the account that asked is not signed in)");
        return refuse(CHANGE_LOCKED);
    }
    match ask {
        Ask::Tree => {
            let started = Instant::now();
            read_tree(engine, &account, &send);
            took("the folder tree", waited, started);
        }
        Ask::Sizes => {
            let started = Instant::now();
            read_sizes(engine, &account, &send);
            took("the local sizes", waited, started);
        }
        Ask::Usage => {
            let started = Instant::now();
            let usage = if still_for(engine, &account) { engine.storage_info() } else { Err(String::new()) };
            // Held for the insights that follow, and only while it is surely this account's.
            held.usage = match &usage {
                Ok(usage) if still_for(engine, &account) => Some((generation, Instant::now(), *usage)),
                _ => None,
            };
            send(Answer::Usage(usage));
            took("the use", waited, started);
        }
        Ask::Insights => {
            let started = Instant::now();
            // Taken once: a Try again asks anew.
            let usage = held
                .usage
                .take()
                .filter(|(of, at, _)| *of == generation && at.elapsed() < INSIGHTS_FRESH_FOR)
                .map(|(_, _, usage)| usage);
            let (insights, usage) = insights(engine, &account, usage);
            send(Answer::Insights(insights, usage));
            took("the insights", waited, started);
        }
        Ask::Trash => {
            // Read ahead of the count: a move made meanwhile has the next opening list again.
            let moves = engine.trash_moves();
            let count = engine.trash_count(session);
            // An empty Trash holds 0 bytes (it is not listed); otherwise the server's listed size, if it gave one. The
            // listing reads the whole Trash: the size it gave is said again while nothing says the Trash changed.
            let bytes = match count {
                Ok(0) => Some(0),
                Ok(count) => {
                    let said = held.trash.as_ref().filter(|t| {
                        t.generation == generation
                            && t.moves == moves
                            && t.count == count
                            && t.at.elapsed() < TRASH_SAID_FOR
                    });
                    match said {
                        Some(said) => Some(said.bytes),
                        None => {
                            // The count shows while the Trash is listed.
                            send(Answer::Trash(Ok(count), None));
                            let bytes = engine.trash_bytes(session);
                            if let Some(bytes) = bytes {
                                held.trash = Some(TrashHeld {
                                    generation,
                                    moves,
                                    count,
                                    bytes,
                                    at: Instant::now(),
                                });
                            }
                            bytes
                        }
                    }
                }
                Err(_) => None,
            };
            send(Answer::Trash(count, bytes));
        }
        Ask::Pause(paused) => {
            if engine.set_paused(paused).is_err() {
                log("drive settings: sync was not paused or resumed (the settings file)");
                refuse(PAUSE_FAILED);
            }
        }
        Ask::AtLogin => send(Answer::OpenAtLogin(platform.autostart_enabled().ok())),
        Ask::OpenAtLogin(on) => {
            if platform.set_autostart(on).is_err() {
                log("drive settings: open at login was not changed");
                refuse(OPEN_AT_LOGIN_FAILED);
            } else if !on {
                engine.tell_start_off();
            }
            send(Answer::OpenAtLogin(platform.autostart_enabled().ok()));
        }
        Ask::StartNote => {
            let off = !engine.start_off_told() && platform.autostart_left_off().unwrap_or(false);
            send(Answer::StartNote(off.then_some(crate::frames::global::start_off::WORDS)));
        }
        Ask::StartTold => engine.tell_start_off(),
        Ask::StartOn => {
            if platform.set_autostart(true).is_ok() {
                engine.tell_start_off();
            } else {
                log("drive settings: open at login was not changed");
                send(Answer::StartNote(Some(OPEN_AT_LOGIN_FAILED)));
            }
            send(Answer::OpenAtLogin(platform.autostart_enabled().ok()));
        }
        Ask::Bandwidth => {
            send(Answer::Bandwidth(read_bandwidth(engine, &account)));
            send(Answer::Metered(still_for(engine, &account).then(|| engine.metered_pause().ok()).flatten()));
        }
        Ask::Metered(pause) => {
            if engine.set_metered_pause(session, pause).is_err() {
                log("drive settings: the metered setting was not changed (the session moved on, or the settings file)");
                refuse(METERED_FAILED);
            }
            // What the file holds now, changed or not.
            send(Answer::Metered(still_for(engine, &account).then(|| engine.metered_pause().ok()).flatten()));
        }
        Ask::Limits(change) => {
            // Under the session of the press and no other: the engine asks it again before it writes.
            if engine.set_limits(session, change).is_err() {
                log("drive settings: a limit was not changed (the session moved on, or the settings file)");
                refuse(LIMIT_FAILED);
            }
            // What the file holds now, changed or not: the pane never keeps a limit the engine did not take.
            send(Answer::Bandwidth(read_bandwidth(engine, &account)));
            if change.downloaded_copies_bytes.is_some() {
                read_sizes(engine, &account, &send);
            }
        }
        Ask::Previews => send(Answer::Previews(read_previews(engine, session))),
        Ask::PreviewCap(bytes) => {
            if engine.set_preview_cap(session, bytes).is_err() {
                log("drive settings: the previews limit was not changed");
                refuse(LIMIT_FAILED);
            }
            send(Answer::Previews(read_previews(engine, session)));
        }
        Ask::PreviewClear => {
            if engine.clear_previews(session).is_err() {
                log("drive settings: the previews were not cleared");
                refuse(PREVIEWS_CLEAR_FAILED);
            }
            send(Answer::Previews(read_previews(engine, session)));
        }
        Ask::Repair => match engine.repair_explorer(session) {
            Ok(()) => send(Answer::Repaired(Repair::Idle)),
            Err(ExplorerChangeRefused::Failed) => {
                log("drive settings: File Explorer was not repaired");
                send(Answer::Repaired(Repair::Failed));
            }
            Err(refused) => {
                log("drive settings: File Explorer was not repaired (refused)");
                send(Answer::Repaired(Repair::Idle));
                refuse(refused.words());
            }
        },
        Ask::TurnOff => {
            if let Err(refused) = engine.turn_off_explorer(session) {
                log("drive settings: File Explorer was not turned off");
                refuse(refused.words());
            }
        }
        Ask::Export(crash) => match engine.export_bundle(session, &tools::host_facts()) {
            Ok(saved) => {
                // The crash record goes into the saved bundle; its file is deleted only once it is in there.
                if let Some(record) = crash {
                    if crate::log_file::crash::attach_to_bundle(&saved.path, &record) {
                        record.clear();
                    } else {
                        log("settings: the crash record was not saved with the report");
                    }
                }
                // The size and the lines of the log, and nothing else of it: no name, no path.
                log(format!(
                    "drive settings: support bundle saved: {} bytes, {} log lines",
                    saved.bytes, saved.log_lines
                ));
                let shown = (os.reveal)(&saved.path);
                let draft = (os.open_draft)(&tools::draft_for(&saved.file_name));
                if !shown {
                    log("drive settings: the bundle was saved but not shown in File Explorer");
                }
                send(Answer::Bundle(Bundle::Saved {
                    folder: saved.folder.to_string(),
                    file: saved.file_name,
                    draft_opened: draft,
                    path: saved.path,
                }));
            }
            Err(why) => {
                log("drive settings: the support bundle was not saved");
                send(Answer::Bundle(Bundle::Failed(why.words().to_string())));
            }
        },
        Ask::FreeUp => {
            match freed_by(engine, super::macos_downloaded::system()) {
                Some(bytes) => {
                    log(format!("drive settings: free up space removed {bytes} bytes"));
                    send(Answer::Freed(bytes));
                }
                None => {
                    log("drive settings: free up space did not finish");
                    refuse(FREE_UP_FAILED);
                }
            }
            read_sizes(engine, &account, &send);
        }
        Ask::Keep(keep, release) => {
            if !engine.syncing() {
                log("drive settings: keep on this PC was not changed: sync does not run");
                refuse(KEEP_NOT_SYNCING);
            } else {
                let changes = keep
                    .iter()
                    .map(|id| (id, true))
                    .chain(release.iter().map(|id| (id, false)));
                // Each folder only while the account that asked is still the one signed in.
                let failed = changes
                    .filter(|(id, on)| !still_for(engine, &account) || engine.set_kept(id, *on).is_err())
                    .count();
                if failed > 0 {
                    log(format!("drive settings: {failed} folders were not changed"));
                    refuse(KEEP_FAILED);
                }
            }
            // The tree is read when the dialog opens again (`apply_keep` let go of the one from before).
            read_sizes(engine, &account, &send);
        }
    }
}

/// One line per Storage read: how long it waited behind the worker's earlier jobs, and how long it took itself. No
/// name, path or figure of the account.
fn took(what: &str, waited: Duration, started: Instant) {
    log(format!(
        "drive settings: {what} read in {} ms (waited {} ms for the worker)",
        started.elapsed().as_millis(),
        waited.as_millis()
    ));
}

/// Free up space; `true` when it did not finish. A Mac (`system`): each materialised copy that is not kept goes
/// cloud-only through the File Provider. Elsewhere: the engine's own.
#[cfg(test)]
fn free_up<E: DriveEngine>(engine: &E, system: Option<&dyn super::macos_downloaded::Materialisation>) -> bool {
    freed_by(engine, system).is_none()
}

/// Free up space: the bytes it removed from this PC (`None`: it did not finish). A Mac: the materialised copies it
/// made cloud-only, all or nothing said. Elsewhere: what the engine's own says it removed.
fn freed_by<E: DriveEngine>(engine: &E, system: Option<&dyn super::macos_downloaded::Materialisation>) -> Option<u64> {
    match system {
        Some(source) => {
            let copies = super::macos_downloaded::copies(engine, source).ok()?;
            (super::macos_downloaded::evict_all(source, &copies) == 0)
                .then(|| u64::try_from(super::macos_downloaded::bytes_of(&copies)).unwrap_or(0))
        }
        None => engine.free_up_space().ok(),
    }
}

impl<E: DriveEngine> DriveSettings for EngineDriveSettings<E> {
    /// Every pane but Thumbnails and previews while its host is unbound answers (the module's doc says which rows
    /// of Storage stay empty).
    fn wired(&self, pane: Pane) -> bool {
        matches!(pane, Pane::Storage | Pane::Insights | Pane::Sync | Pane::Bandwidth | Pane::Diagnostics)
            || (pane == Pane::Previews && self.previews.bound())
    }

    /// Controls the engine cannot honour in this version are not drawn (the triage's honest states).
    fn shows(&self, control: Control) -> bool {
        match control {
            // The engine stores the setting and nothing honours it.
            Control::StatusOnFiles => false,
            // The engine's tick holds sync on a metered network while the file says `metered`.
            // Only Windows detects a metered network: a saved choice would never be applied on a Mac (BWD-04).
            Control::SyncOnMetered => !cfg!(target_os = "macos"),
            // Only Windows evicts downloaded copies to a limit; a Mac's are the system's (SYN-07).
            Control::DownloadLimit => !cfg!(target_os = "macos"),
            Control::SpeedTest => SPEED_TEST_ON,
            // The store answers: its figure and its cap are true.
            Control::PreviewsRow => self.mine() && self.previews_fig.is_some(),
        }
    }

    fn window_shown(&mut self, shown: bool) {
        // A read that ended while the window was closed left what it could not do again: done when it shows.
        self.shown_due |= shown && !self.shown && (self.insights_old || self.sizes_old);
        self.shown = shown;
    }

    /// The gate or the account changed: what the window held goes now, a new generation starts, and an open vault
    /// is read again. Only then the worker's answers: one counts when it was asked in this generation and is for
    /// the account the window sees.
    fn pump(&mut self, _seconds: f64) -> (bool, bool) {
        let mut changed = false;
        let view = self.engine.view();
        let now = (view.gate, self.engine.account());
        if now != self.seen {
            self.seen = now;
            self.generation += 1;
            self.on_pc = None;
            self.trash_bytes = None;
            self.previews_fig = None;
            self.open_at_login = None;
            // One that is known stays: over a lock the line comes back, and `start_note` hides it meanwhile.
            if matches!(self.start_note, StartNote::Asked) {
                self.start_note = StartNote::NotAsked;
            }
            self.usage = None;
            self.trash = None;
            self.usage_unreached = false;
            self.trash_unreached = false;
            self.bandwidth = None;
            self.metered_pause = None;
            self.rate = None;
            self.totals = None;
            self.keep = Keep::Failed;
            self.insights_at = None;
            self.insights_reading = false;
            self.insights_old = false;
            self.sizes_at = None;
            self.sizes_out = None;
            self.sizes_old = false;
            self.tree_at = None;
            self.tree_out = None;
            self.tree_old = false;
            self.tree_landed = false;
            self.keep_out = None;
            self.tree_wanted = false;
            self.pressed = Pressed::default();
            self.pausing = None;
            self.repair = Repair::Idle;
            self.speed = SpeedTest::Idle;
            self.bundle = Bundle::None;
            self.said = None;
            self.insights = if self.seen.0 == GateState::Ready {
                Insights::Loading
            } else {
                Insights::Failed(INSIGHTS_LOCKED.into())
            };
            // Signed in or unlocked: the small figures now, and what the pane on screen shows. Nothing is sent while the
            // vault is locked.
            if self.seen.0 == GateState::Ready && self.seen.1.is_some() {
                if self.open != Some(Pane::Storage) {
                    self.send(Ask::Usage);
                }
                self.send(Ask::AtLogin);
                self.send(Ask::Previews);
                self.ask_open_pane();
                if self.open == Some(Pane::Bandwidth) {
                    self.send(Ask::Bandwidth);
                }
            }
            changed = true;
        }
        // Once in a run of the app, as soon as somebody is signed in with the vault open.
        if matches!(self.start_note, StartNote::NotAsked)
            && self.seen.0 == GateState::Ready
            && self.seen.1.is_some()
            && self.send(Ask::StartNote)
        {
            self.start_note = StartNote::Asked;
        }
        // A sync that ended (the engine's report leaves Syncing, or its first report) may have changed the figures:
        // they are old now, and are worked out again only for the pane that is shown.
        if view.reported != self.reported {
            use beebeeb_engine::engine_status::State as Reported;
            let ended = view.reported.is_some_and(|r| r != Reported::Syncing)
                && matches!(self.reported, None | Some(Reported::Syncing));
            self.reported = view.reported;
            if ended && self.mine() {
                self.insights_old = true;
                self.sizes_old = true;
                self.tree_old = true;
                self.ask_open_pane();
            }
        }
        if self.shown && self.shown_due {
            self.ask_open_pane();
        }
        while let Ok(Tagged {
            generation,
            number,
            whose,
            answer,
        }) = self.inbox.try_recv()
        {
            if generation != self.generation {
                // Asked before the gate or the account changed: dropped, never drawn. Only that opening at login was not
                // changed is kept: it is of this computer, and `start_note` hides it while the vault is locked.
                if matches!(answer, Answer::StartNote(Some(OPEN_AT_LOGIN_FAILED))) {
                    self.start_note = StartNote::Known(Some(OPEN_AT_LOGIN_FAILED));
                    changed = true;
                }
                continue;
            }
            if matches!(answer, Answer::Done) {
                changed |= self.job_over(number);
                continue;
            }
            changed = true;
            let mine = self.seen.0 == GateState::Ready && whose.is_some() && whose == self.seen.1;
            match answer {
                Answer::Refused(words) => self.toast = Some(words),
                Answer::Insights(insights, usage) => {
                    self.insights_reading = false;
                    if mine {
                        self.insights_at = Some(Instant::now());
                        self.insights = insights;
                        // A use Beebeeb did not say this time keeps the last one: the card stays drawn.
                        if usage.is_some() {
                            self.usage = usage;
                        }
                        // A sync ended while it was worked out: read once more.
                        if self.insights_old && self.shown && matches!(self.open, Some(Pane::Insights | Pane::Storage)) {
                            self.ask_insights();
                        }
                    } else {
                        // The account left while it was worked out: nothing of it is kept; Try again asks anew.
                        self.insights = Insights::Failed(INSIGHTS_FAILED.into());
                    }
                }
                _ if !mine => {}
                // A tree read before the last Apply shows the choice from before it.
                Answer::Keep(keep) if number >= self.pressed.keep => {
                    self.tree_at = Some(Instant::now());
                    self.tree_landed = true;
                    self.keep = keep;
                }
                Answer::Freed(bytes) => self.said = Some(freed_words(bytes)),
                Answer::Trash(count, bytes) => {
                    self.trash_unreached = no_way(&count);
                    let count = count.ok();
                    // The count comes ahead of its size: a size that is held stays while the same count is listed again.
                    if bytes.is_some() || count != self.trash {
                        self.trash_bytes = bytes;
                    }
                    self.trash = count;
                }
                // Read ahead of the insights: Storage draws its bar on this. The insights' own answer follows.
                Answer::Usage(usage) => {
                    self.usage_unreached = no_way(&usage);
                    if let Ok(usage) = usage {
                        self.usage = Some(usage);
                    }
                }
                Answer::OnThisPc(mut on_pc) => {
                    // Read before the last press on the limit: the sizes count, its limit is the one from before.
                    if number < self.pressed.downloaded
                        && let (Some(new), Some(held)) = (&mut on_pc, &self.on_pc)
                    {
                        new.limit_bytes = held.limit_bytes;
                    }
                    self.on_pc = on_pc;
                }
                Answer::Bandwidth(read) if number >= self.pressed.limits => self.bandwidth = read,
                Answer::Metered(read) if number >= self.pressed.metered => self.metered_pause = read,
                Answer::Previews(fig) if number >= self.pressed.previews => self.previews_fig = fig,
                Answer::OpenAtLogin(on) if number >= self.pressed.at_login => self.open_at_login = on,
                Answer::StartNote(note) if number >= self.pressed.at_login => self.start_note = StartNote::Known(note),
                // Asked for before the last press on that control: the press's own answer follows.
                Answer::Keep(_)
                | Answer::Bandwidth(_)
                | Answer::Metered(_)
                | Answer::Previews(_)
                | Answer::OpenAtLogin(_)
                | Answer::StartNote(_)
                | Answer::Done => {}
                Answer::Repaired(repair) => self.repair = repair,
                Answer::Speed(test) => self.speed_test_reported(test),
                Answer::Bundle(bundle) => self.bundle = bundle,
            }
        }
        // Win-20c: Free up space's "Checking N files before freeing" is drawn again as its count changes.
        let checking = beebeeb_engine::engine_bridge::syncflow::checking_before_freeing();
        changed |= std::mem::replace(&mut self.checking_before_freeing, checking) != checking;
        changed |= self.previews.pump();
        changed |= self.thumb_repair.as_ref().is_some_and(|repair| repair.take_changed());
        // App activity: a sample every 2 seconds while Diagnostics is shown; the rates are the engine's newest
        // bandwidth sample, read only when a sample is due.
        let sampling = self.activity.running();
        // Bandwidth's "Right now": the newest sample, every 2 seconds while the pane is shown.
        let rate_wanted = self.open == Some(Pane::Bandwidth) && self.mine();
        if rate_wanted {
            changed |= self.pump_rate(Instant::now());
        }
        if sampling {
            changed |= self.activity_tick(Instant::now());
        }
        (changed, !self.idle() || sampling || rate_wanted)
    }

    fn ask_again(&mut self) -> bool {
        if !self.mine() {
            return false;
        }
        let mut asked = self.previews.ask_again();
        if self.usage_unreached {
            asked |= self.send(Ask::Usage);
        }
        if self.trash_unreached {
            asked |= self.send(Ask::Trash);
        }
        if !self.insights_reading && matches!(&self.insights, Insights::Failed(why) if why == INSIGHTS_OFFLINE) {
            self.ask_insights();
            asked = true;
        }
        asked
    }

    /// The window left Settings: the App activity sampler stops and its samples go, whatever pane was open.
    fn closed(&mut self) {
        self.open = None;
        self.activity.hide();
        self.previews.closed();
    }

    /// A pane of Drive's settings opened: insights reads again when what it holds is old (P2-3).
    fn opened(&mut self, pane: Pane) {
        self.open = Some(pane);
        self.shown_due = false;
        if pane == Pane::Diagnostics {
            self.activity.show();
        } else {
            self.activity.hide();
        }
        if pane == Pane::Previews {
            self.previews.opened();
        } else {
            self.previews.closed();
        }
        if pane == Pane::General {
            self.send(Ask::AtLogin);
        }
        self.ask_shown(pane);
        // Bandwidth is read when its pane opens (and after a change), never at launch.
        if pane == Pane::Bandwidth {
            self.send(Ask::Bandwidth);
        }
    }

    /// A refused change: the window's toast says it once (P2-6).
    fn take_toast(&mut self) -> Option<&'static str> {
        self.toast.take().or_else(|| self.previews.take_toast())
    }

    fn take_said(&mut self) -> Option<String> {
        self.said.take()
    }

    fn storage(&self) -> Storage {
        let mine = self.mine();
        let on_pc = self.on_pc.filter(|_| mine);
        let usage = self.usage.filter(|_| mine);
        Storage {
            used: usage.map(|(used, _)| size_words(used)).unwrap_or_default(),
            total: usage.map(|(_, quota)| size_words(quota)).unwrap_or_default(),
            shares: [
                usage
                    .filter(|(_, quota)| *quota > 0)
                    .map_or(0.0, |(used, quota)| (used as f64 / quota as f64).clamp(0.0, 1.0) as f32),
                0.0,
            ],
            kinds: self.use_kinds(mine),
            // The size of what is in it (the frame's); the item count when the server listed no size.
            trash: self.trash.filter(|_| mine).map_or_else(String::new, |n| {
                match self.trash_bytes {
                    Some(bytes) => size_words(i64::try_from(bytes).unwrap_or(i64::MAX)),
                    None => count_words(n as usize, "item", "items"),
                }
            }),
            downloaded: KeptOnPc {
                used: on_pc.map(|p| binary_words(p.downloaded)).unwrap_or_default(),
                limit: on_pc.map_or_else(
                    || download_limit(0, 0, None),
                    |p| download_limit(p.limit_bytes, p.downloaded, p.disk_free),
                ),
            },
            previews: self.previews_fig.filter(|_| mine).map_or_else(
                || KeptOnPc {
                    used: String::new(),
                    limit: Limit { gb: 0, min_gb: 0, max_gb: 0, at: 0.0, says: String::new() },
                },
                |p| {
                    KeptOnPc {
                        used: binary_words(i64::try_from(p.used).unwrap_or(i64::MAX)),
                        limit: preview_limit(p.low, p.cap, p.high),
                    }
                },
            ),
            offline: on_pc.map(|p| size_words(p.kept_bytes)).unwrap_or_default(),
        }
    }

    /// Downloaded copies: stored in this PC's settings file through the engine, under the session of the press; the
    /// engine's eviction works to it. Previews: the store's own cap, which the store trims to at once.
    fn set_limit(&mut self, which: Kept, gb: u32) {
        match which {
            Kept::Downloaded => {
                let bytes = i64::from(gb) * 1_000_000_000;
                if self.change(Ask::Limits(TransferLimitsChange {
                    downloaded_copies_bytes: Some(bytes),
                    ..TransferLimitsChange::default()
                })) {
                    self.pressed.downloaded = self.sent;
                    if let Some(on_pc) = &mut self.on_pc {
                        on_pc.limit_bytes = bytes;
                    }
                }
            }
            Kept::Previews => {
                let cap = u64::from(gb) * PREVIEW_GB;
                if self.change(Ask::PreviewCap(cap)) {
                    self.pressed.previews = self.sent;
                    if let Some(figures) = &mut self.previews_fig {
                        figures.cap = cap;
                    }
                }
            }
        }
    }

    /// Downloaded copies: the engine's Free up space (never a kept file, never an unsent change). Previews: no engine
    /// call here: it empties the preview store (the previews kept on the server stay).
    fn clear(&mut self, which: Kept) {
        self.change(match which {
            Kept::Downloaded => Ask::FreeUp,
            Kept::Previews => Ask::PreviewClear,
        });
    }

    fn sync(&self) -> SyncPane {
        let mut view = self.engine.view();
        let mine = self.mine();
        // Pause and Resume show at the press.
        if let Some((paused, _)) = self.pausing.filter(|_| mine) {
            view.paused = paused;
        }
        let on_pc = self.on_pc.filter(|_| mine);
        let says = super::sync::sync_line(&view, on_pc.and_then(|p| p.last_change), chrono::Local::now());
        SyncPane {
            progress: view.left.map(|l| SyncProgress {
                files: l.files,
                bytes_left: l.bytes_left,
                bytes_total: l.bytes_total,
            }),
            in_explorer: view.explorer == Explorer::Added,
            finder_ready: self.engine.finder_ready(),
            status_on_files: on_pc.is_some_and(|p| p.status_on_files),
            repair: if mine { self.repair } else { Repair::Idle },
            status: if view.paused {
                SyncStatus::Paused
            } else if beebeeb_engine::power::current() == Some(beebeeb_engine::power::PausedFor::Metered) {
                SyncStatus::WaitingMetered(METERED_WORDS.into())
            } else {
                SyncStatus::Running(says)
            },
            open_at_login: self.open_at_login.filter(|_| mine).unwrap_or(false),
            // In the limit's unit, as the Storage page and "Free up space" say it: never above the limit under it.
            downloaded: on_pc.map(|p| binary_words(p.downloaded)).unwrap_or_default(),
            limit_gb: on_pc.map_or(0, |p| limit_gb(p.limit_bytes)),
            offline: on_pc
                .map(|p| {
                    format!(
                        "{} · {}",
                        count_words(p.kept_items, "item", "items"),
                        size_words(p.kept_bytes)
                    )
                })
                .unwrap_or_default(),
            not_uploaded: None,
        }
    }

    fn set_open_at_login(&mut self, on: bool) {
        if self.change(Ask::OpenAtLogin(on)) {
            self.pressed.at_login = self.sent;
            self.open_at_login = Some(on);
            self.start_note = StartNote::Known(None);
        }
    }

    fn start_note(&self) -> Option<&'static str> {
        let StartNote::Known(Some(words)) = self.start_note else {
            return None;
        };
        self.mine().then_some(words)
    }

    fn start_note_unseen(&self) -> bool {
        !self.start_told && self.start_note().is_some()
    }

    fn start_note_shown(&mut self) {
        if !self.start_told && self.send(Ask::StartTold) {
            self.start_told = true;
        }
    }

    /// The line goes at the press; when it did not work it comes back and says so, with the same button.
    fn turn_start_on(&mut self) {
        if self.change(Ask::StartOn) {
            self.pressed.at_login = self.sent;
            self.start_note = StartNote::Known(None);
            self.open_at_login = Some(true);
        }
    }

    fn close_start_note(&mut self) {
        self.start_note_shown();
        self.start_note = StartNote::Known(None);
    }

    /// Shown at the press; the handle's view says it once the settings file took it.
    fn set_paused(&mut self, paused: bool) {
        if self.change(Ask::Pause(paused)) {
            self.pausing = Some((paused, self.sent));
        }
    }

    /// The engine lifts its metered hold until the connection changes; `sync()` says so after its next tick.
    fn sync_anyway(&mut self) {
        self.engine.sync_anyway();
    }

    /// Sync stops and starts again into the configured folder (the registration path Setup's "Try again" asks);
    /// the row says "Repairing..." while it runs, and a refusal says why.
    fn repair(&mut self) {
        if self.repair == Repair::Running {
            return;
        }
        if self.mine() && self.send(Ask::Repair) {
            self.repair = Repair::Running;
        } else {
            self.toast = Some(CHANGE_LOCKED);
        }
    }

    /// Refused (and said) while changes wait to upload; else sync stops and the folder's registration is removed.
    fn turn_off_explorer(&mut self) {
        self.change(Ask::TurnOff);
    }

    /// The two limits as the settings file holds them and the last 20 hours of traffic, only while they are the
    /// signed-in account's read. Everything the engine has no answer for stays as the empty pane draws it: no live
    /// figure, no device, no speed test; the metered switch is the pane's default and is not the engine's to read.
    fn bandwidth(&self) -> Bandwidth {
        if !self.mine() {
            return Bandwidth::default();
        }
        // The speed test is the source's own state; the limits and the traffic wait for their read.
        let Some((limits, history)) = self.bandwidth.clone() else {
            return Bandwidth {
                test: self.speed.clone(),
                ..self.live(Bandwidth::default())
            };
        };
        Bandwidth {
            upload_limit: mbps(limits.upload_kib_per_s),
            download_limit: mbps(limits.download_kib_per_s),
            history: history.unwrap_or_default(),
            test: self.speed.clone(),
            sync_on_metered: self.metered_pause.is_none_or(|pause| !pause),
            ..self.live(Bandwidth::default())
        }
    }

    /// No metered-network detection exists: no switch is drawn (`shows`), and a press that arrives anyway changes
    /// nothing and says so.
    fn set_sync_on_metered(&mut self, on: bool) {
        if self.change(Ask::Metered(!on)) {
            self.pressed.metered = self.sent;
            self.metered_pause = Some(!on);
        }
    }

    /// The engine's tick reads and honours the setting (`power::decide`).
    fn metered_control(&self) -> bool {
        !cfg!(target_os = "macos")
    }

    /// Start the speed test against Beebeeb's own servers on a thread of its own (it takes up to 90 seconds and
    /// must not hold Pause or Keep up); one test at a time. Its steps arrive through `pump`.
    fn run_speed_test(&mut self) {
        if self.speed.running() {
            return;
        }
        if self.mine() && self.start_speed_test() {
            self.speed = tools::started();
        } else {
            self.toast = Some(CHANGE_LOCKED);
        }
    }

    /// Where the speed test stands, as the window is told it. A test of an earlier generation never gets here
    /// (`pump` drops it); one reported while no account is the window's is ignored.
    fn speed_test_reported(&mut self, now: SpeedTest) {
        if self.mine() {
            self.speed = now;
        }
    }

    /// What the page can say: the app's own CPU, memory and transfer rates (sampled while the pane is shown; none
    /// before the first sample) and where the last export ended.
    fn diagnostics(&self) -> Diagnostics {
        Diagnostics {
            activity: self.activity.rows(),
            bundle: if self.mine() { self.bundle.clone() } else { Bundle::None },
        }
    }

    /// Save the bundle (the build, the system, what the app was doing, the queue counts, an error code, the last error
    /// message and the last lines of the log, all redacted by the engine), show it in File Explorer and open a draft to
    /// support. Called once per press, never by showing a page.
    fn export_bundle(&mut self) {
        self.export(None);
    }

    fn export_bundle_with_crash(&mut self, record: crate::log_file::crash::CrashRecord) {
        self.export(Some(record));
    }

    /// An earlier export is not this press's: a dialog that opens fresh starts with none, unless one is still out.
    fn forget_bundle(&mut self) {
        if !matches!(self.bundle, Bundle::Saving) {
            self.bundle = Bundle::None;
        }
    }

    /// The banner's "Show in File Explorer": the saved file of this account's last export, shown by the OS.
    fn reveal_bundle(&mut self) -> bool {
        match self.diagnostics().bundle {
            Bundle::Saved { path, .. } => (self.os.reveal)(&path),
            _ => false,
        }
    }

    /// "Choose photo": the OS's photo picker (a worker's call: it blocks), then the pick measured here.
    fn choose_photo(&mut self) {
        let platform = self.platform.clone();
        self.previews
            .choose_photo(std::sync::Arc::new(move |title, start| platform.pick_photo(title, start)));
    }

    /// Stored in this PC's settings file through the engine, under the session of the press; the engine's upload
    /// and download paths read it for every transfer. The pane shows the choice at the press, then the limit the file
    /// holds after the change.
    fn set_speed_limit(&mut self, direction: Direction, limit: Option<u32>) {
        let limit = kib_per_s(limit);
        let sent = self.change(Ask::Limits(match direction {
            Direction::Upload => TransferLimitsChange {
                upload_kib_per_s: Some(limit),
                ..TransferLimitsChange::default()
            },
            Direction::Download => TransferLimitsChange {
                download_kib_per_s: Some(limit),
                ..TransferLimitsChange::default()
            },
        }));
        if sent {
            self.pressed.limits = self.sent;
            if let Some((limits, _)) = &mut self.bandwidth {
                match direction {
                    Direction::Upload => limits.upload_kib_per_s = limit,
                    Direction::Download => limits.download_kib_per_s = limit,
                }
            }
        }
    }

    /// What is held, only while it is the signed-in account's (P2-5): a locked vault lends the locked sentence, an
    /// account the last `pump` has not seen yet lends "loading", whatever is still stored.
    fn insights(&self) -> &Insights {
        if self.mine() {
            &self.insights
        } else if self.unlocked() {
            &self.loading
        } else {
            &self.locked
        }
    }

    fn reload_insights(&mut self) {
        self.insights = Insights::Loading;
        // Storage's Try again: the bar's figures first, as when the pane opens.
        if self.open == Some(Pane::Storage) && !self.insights_reading {
            self.ask_usage();
        }
        self.ask_insights();
    }

    /// A read that is out and nothing held to draw meanwhile: "loading", never "couldn't load".
    fn keep(&self) -> Keep {
        match &self.keep {
            _ if !self.mine() => Keep::Failed,
            held @ Keep::Ready { .. } => held.clone(),
            _ if self.tree_out.is_some() || self.tree_wanted => Keep::Loading,
            held => held.clone(),
        }
    }

    fn reload_keep(&mut self) {
        self.read_tree_again();
    }

    /// The tree reads every row of the file list, so only now, and only when none is held or it is old.
    fn keep_opened(&mut self) {
        let fresh = !self.tree_old
            && self.tree_at.is_some_and(|at| at.elapsed() < INSIGHTS_FRESH_FOR)
            && matches!(self.keep, Keep::Ready { .. })
            && self.mine();
        if !fresh {
            self.read_tree_again();
        }
    }

    fn keep_landed(&mut self) -> bool {
        std::mem::take(&mut self.tree_landed)
    }

    /// Only the folders named: each newly kept or newly released folder alone, through the pin change. Refused
    /// while sync does not run. The tree from before it goes: the dialog reads what is stored when it opens again.
    fn apply_keep(&mut self, keep: &[String], release: &[String]) {
        if keep.is_empty() && release.is_empty() {
            return;
        }
        if self.change(Ask::Keep(keep.to_vec(), release.to_vec())) {
            self.pressed.keep = self.sent;
            self.keep_out = Some(self.sent);
            self.keep = Keep::Failed;
            self.tree_out = None;
        }
    }

    fn photo_previews(&self) -> crate::frames::settings::previews::PhotoPreviews {
        self.previews.photo_previews()
    }

    fn set_photo_previews(&mut self, on: bool) {
        self.previews.set_on(on);
    }

    fn previews_cost(
        &self,
        size: crate::frames::settings::previews::PreviewSize,
        format: crate::frames::settings::previews::PreviewFormat,
    ) -> Option<String> {
        self.previews.cost(size, format)
    }

    fn apply_previews(
        &mut self,
        size: crate::frames::settings::previews::PreviewSize,
        format: crate::frames::settings::previews::PreviewFormat,
    ) {
        self.previews.apply(size, format);
    }

    fn rebuild_previews(&mut self) {
        self.previews.rebuild();
    }

    fn reload_previews(&mut self) {
        self.previews.reload();
    }

    fn thumbnail_repair(&self) -> Option<crate::frames::settings::previews::ThumbRepairView> {
        use super::thumb_repair::Phase;
        let status = self.thumb_repair.as_ref()?.status();
        Some(crate::frames::settings::previews::ThumbRepairView {
            running: status.running(),
            done: status.done,
            total: status.total,
            made: status.made,
            note: match status.phase {
                Phase::Held(words) => Some(words),
                Phase::Stopped => Some("Stopped."),
                _ => None,
            },
            ran: !matches!(status.phase, Phase::Idle),
        })
    }

    fn start_thumbnail_repair(&mut self) {
        if let Some(repair) = &self.thumb_repair {
            repair.start();
        }
    }

    fn stop_thumbnail_repair(&mut self) {
        if let Some(repair) = &self.thumb_repair {
            repair.stop();
        }
    }
}

impl<E: DriveEngine> EngineDriveSettings<E> {
    /// Job `number` is over, whichever way it ended. `true`: something drawn changed by that alone.
    fn job_over(&mut self, number: u64) -> bool {
        if self.sizes_out == Some(number) {
            self.sizes_out = None;
            self.sizes_at = Some(Instant::now());
            // A sync ended while they were worked out: read once more.
            if self.sizes_old
                && self.shown
                && matches!(self.open, Some(Pane::Sync | Pane::Storage | Pane::Bandwidth))
            {
                self.read_sizes_again();
            }
        }
        // The view says it now, or that it did not happen.
        let paused = self.pausing.is_some_and(|(_, job)| job == number);
        if paused {
            self.pausing = None;
        }
        let tree = self.tree_out == Some(number);
        if tree {
            self.tree_out = None;
        }
        // The Apply is through: the dialog that opened meanwhile gets the tree as it is stored now.
        if self.keep_out == Some(number) {
            self.keep_out = None;
            if std::mem::take(&mut self.tree_wanted) {
                self.read_tree_again();
            }
        }
        paused || tree
    }

    /// No job is waiting or running.
    pub(crate) fn idle(&self) -> bool {
        self.pending.load(Ordering::SeqCst) == 0
    }
}
