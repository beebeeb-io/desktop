//! What Drive's own settings panes show (Storage, Storage insights, Sync and File Explorer,
//! Thumbnails and previews, Bandwidth, Diagnostics): `DriveSettings`, and the fixture that
//! holds exactly the board's sample content.
//!
//! A pane never invents a value: every figure, name and state it draws comes from here, as
//! the words the board shows. The running app uses `EngineDriveSettings` (`engine_host/drive_settings.rs`);
//! `BoardDrive` is the board's sample content for development builds and tests, and a shipping build starts on
//! `UnwiredDrive` (`wired()` is `false`) until the engine is bound.

use super::bandwidth_data::{Bandwidth, BoardBandwidth, Direction, SpeedTest};

/// Which of the two per-PC limits (DW-0713, DW-0714).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kept {
    /// Downloaded files (DW-0714).
    Downloaded,
    /// Thumbnails and previews (DW-0713).
    Previews,
}

impl Kept {
    pub fn title(self) -> &'static str {
        match self {
            Self::Downloaded => "Downloaded files",
            Self::Previews => "Thumbnails and previews",
        }
    }
}

/// A limit on what Beebeeb keeps on this PC, and the range it may be set in (DW-0713: "from
/// 1 GB to half of the free space on this PC"; downloaded files: 1 GB to the free space). Downloaded files' `gb` 0 is
/// no limit (the slider then stands at its range's start, and the dialog says "No limit").
#[derive(Clone, PartialEq, Debug)]
pub struct Limit {
    pub gb: u32,
    pub min_gb: u32,
    pub max_gb: u32,
    /// Where the board draws the knob for `gb`, 0 to 1.
    pub at: f32,
    /// What the limit means right now, under the slider.
    pub says: String,
}

impl Limit {
    /// Where the knob is for `gb`: the stored limit's own place, else along the range.
    pub fn at_for(&self, gb: u32) -> f32 {
        if gb == self.gb || self.max_gb <= self.min_gb {
            return self.at;
        }
        (gb.saturating_sub(self.min_gb) as f32 / (self.max_gb - self.min_gb) as f32).clamp(0.0, 1.0)
    }
    /// The limit a knob at `at` (0 to 1) stands for.
    pub fn gb_at(&self, at: f32) -> u32 {
        let span = self.max_gb.saturating_sub(self.min_gb) as f32;
        (self.min_gb as f32 + at.clamp(0.0, 1.0) * span).round() as u32
    }
}

/// One thing Beebeeb keeps on this PC: how much it holds now, and its limit.
#[derive(Clone, PartialEq, Debug)]
pub struct KeptOnPc {
    /// "18.4 GB".
    pub used: String,
    pub limit: Limit,
}

/// What a row of the account's use stands for (its glyph).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UseKind {
    Photos,
    Files,
    Previews,
}

/// The Storage pane (DW-0712).
#[derive(Clone, PartialEq, Debug)]
pub struct Storage {
    /// "240 GB" of "1 TB".
    pub used: String,
    pub total: String,
    /// The meter's two parts, as shares of the whole: files and photos, then the rest.
    pub shares: [f32; 2],
    pub kinds: Vec<(UseKind, &'static str, String)>,
    pub trash: String,
    pub downloaded: KeptOnPc,
    pub previews: KeptOnPc,
    pub offline: String,
}

/// One kind of file in Storage insights' By type (DW-0783).
#[derive(Clone, PartialEq, Debug)]
pub struct KindShare {
    pub name: String,
    /// "221.6 GB · 3,140 files".
    pub says: String,
    /// Its bar against the largest kind's, 0 to 1.
    pub share: f32,
}

/// One of the largest files (DW-0783).
#[derive(Clone, PartialEq, Debug)]
pub struct LargeFile {
    /// The file's id in the account: what Files selects when the row is pressed.
    pub id: String,
    /// The whole path (the row's name for assistive technology and its tooltip).
    pub path: String,
    /// The path as the row shows it, cut in the middle so the file name stays readable.
    pub shown: String,
    pub kind: String,
    pub size: String,
}

/// Storage insights, once loaded (DW-0783).
#[derive(Clone, PartialEq, Debug)]
pub struct InsightsData {
    pub used: String,
    pub total: String,
    pub plan: String,
    pub share: f32,
    pub used_says: String,
    pub free_says: String,
    pub totals: String,
    pub kinds: Vec<KindShare>,
    pub largest_says: String,
    pub largest: Vec<LargeFile>,
    /// "And 43 more, down to " and "48 MB".
    pub more: Option<(String, String)>,
}

/// Where Storage insights stands (DW-0783, b, c, d).
#[derive(Clone, PartialEq, Debug)]
pub enum Insights {
    Loading,
    /// Could not load: the reason, in the engine's words.
    Failed(String),
    /// No files and no bytes.
    Empty,
    Ready(Box<InsightsData>),
}

/// Where sync stands, as the Status row says it (DW-0746, DW-0746e).
#[derive(Clone, PartialEq, Debug)]
pub enum SyncStatus {
    /// Running: the row's words ("Up to date · last change 2 min ago").
    Running(String),
    /// Paused by the person.
    Paused,
    /// Waiting because this PC is on a metered connection and sync on metered connections
    /// is off: the row's words.
    WaitingMetered(String),
}

/// Where a repair of Beebeeb in File Explorer stands (DW-0746c, DW-0746d).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Repair {
    Idle,
    Running,
    /// The last repair did not finish; nothing needs undoing.
    Failed,
}

/// Files and bytes still to go, and the batch's bytes in all (the bar's whole).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SyncProgress {
    pub files: u32,
    pub bytes_left: u64,
    pub bytes_total: u64,
}

/// Sync and File Explorer (DW-0746).
#[derive(Clone, PartialEq, Debug)]
pub struct SyncPane {
    /// What the running engine says is still to go, only while it moves files: the Syncing card's
    /// "12 files · 48 MB left" and its bar.
    pub progress: Option<SyncProgress>,
    /// Beebeeb has its location in File Explorer's navigation pane.
    pub in_explorer: bool,
    /// A Mac: Beebeeb's Finder location is set up and ready (`finder_setup`). `in_explorer` is Windows' fact and
    /// never true on a Mac: reading it there said "Off" while Beebeeb was in Finder (SYN-01).
    pub finder_ready: bool,
    pub status_on_files: bool,
    pub repair: Repair,
    pub status: SyncStatus,
    pub open_at_login: bool,
    /// "18.4 GB" downloaded, against a limit of so many GB.
    pub downloaded: String,
    pub limit_gb: u32,
    /// "3 items · 1.4 GB".
    pub offline: String,
    /// Files made in File Explorer that have not uploaded yet: how many, and their size
    /// (DW-0746b counts them before the location is turned off).
    pub not_uploaded: Option<(u32, String)>,
}

/// A control a source may not be able to honour: it is not drawn where the source says so (the honest state of a
/// setting no engine call answers for).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Control {
    /// Sync and File Explorer: "Show sync status on files".
    StatusOnFiles,
    /// Bandwidth: "Sync on metered connections".
    SyncOnMetered,
    /// Bandwidth: the speed test, and the link to it in Diagnostics.
    SpeedTest,
    /// Sync and Finder: the "Limit" row of "Space on this PC" and its dialog. Hidden where nothing evicts to a
    /// limit (a Mac: its downloaded copies are the system's, `macos_downloaded.rs`).
    DownloadLimit,
    /// Storage: the "Thumbnails and previews" row of "On this PC". Hidden until a source can say what previews hold
    /// and what limit they have.
    PreviewsRow,
}

/// What Drive's settings panes read and change.
pub trait DriveSettings {
    /// Beebeeb was reached (`shell::ask_again`): what failed to load for want of a connection is asked again, once.
    /// `true`: something was asked.
    fn ask_again(&mut self) -> bool {
        false
    }
    /// Whether `control` is drawn. A source with nothing behind it says `false`: no switch that does nothing.
    fn shows(&self, control: Control) -> bool {
        let _ = control;
        true
    }
    /// `false` for a pane nothing answers for yet: it draws the shell's "not built yet" frame
    /// instead of any value.
    fn wired(&self, pane: super::Pane) -> bool {
        let _ = pane;
        true
    }
    /// A pane of these was opened (the route moved to it): a source that reads late reads again when what it holds
    /// is old.
    fn opened(&mut self, _pane: super::Pane) {}
    /// The window left Settings (the route is elsewhere): whatever a pane started on its own (a sampler) stops.
    fn closed(&mut self) {}
    /// A change the person asked for was refused since the last frame: the settings window's toast says it (a fixed
    /// sentence). Taken once.
    fn take_toast(&mut self) -> Option<&'static str> {
        None
    }
    /// Words built from figures the window says once, as a toast (what Free up space freed). Taken once.
    fn take_said(&mut self) -> Option<String> {
        None
    }
    /// The account's use and what this PC keeps. Engine: account usage by kind, the Trash
    /// size, the two caches' sizes and limits, the pinned (available offline) size.
    fn storage(&self) -> Storage;
    /// Store a limit. Engine: set the cache limit; lowering it below what is in use removes
    /// the oldest copies straight away (DW-0714).
    fn set_limit(&mut self, which: Kept, gb: u32);
    /// Remove every copy of `which` from this PC (never an Available offline file, never an
    /// open one). Engine: clear the cache; File Explorer then shows the files as online only.
    fn clear(&mut self, which: Kept);
    /// Sync and File Explorer. Engine: the cloud-files registration, the shell status
    /// setting, the sync state, the login item, the cache size and limit, the pinned set.
    fn sync(&self) -> SyncPane;
    /// Put the PC column's states on files in File Explorer, or not. The engine cannot switch Explorer's status, so
    /// the pane draws no row for it (`Control::StatusOnFiles`) and the engine's source keeps this default.
    fn set_status_on_files(&mut self, _on: bool) {}
    /// Open Beebeeb when the person logs in (a login item), or not.
    fn set_open_at_login(&mut self, on: bool);
    /// The line in Files that Beebeeb doesn't open at login, or why turning it on did not work. `None`: nothing to say.
    fn start_note(&self) -> Option<&'static str> {
        None
    }
    /// It is there and was not on screen yet in this run.
    fn start_note_unseen(&self) -> bool {
        false
    }
    /// It is on screen: it is not said again after this run.
    fn start_note_shown(&mut self) {}
    /// "Turn on" in that line.
    fn turn_start_on(&mut self) {}
    /// The cross of that line.
    fn close_start_note(&mut self) {}
    /// Pause or resume syncing.
    fn set_paused(&mut self, paused: bool);
    /// Sync on this metered connection until the PC leaves it; the setting stays off (DW-0746e).
    fn sync_anyway(&mut self);
    /// Repair Beebeeb in File Explorer (DW-0746c): the row says Repairing… while it runs.
    fn repair(&mut self);
    /// Remove Beebeeb from File Explorer (DW-0746b): Windows unregisters its folder.
    fn turn_off_explorer(&mut self);
    /// Storage insights. Engine: usage plus the breakdown by kind and the 50 largest files,
    /// worked out on this PC from the decrypted file list. Lent, never copied: a page asks
    /// on every draw, and the answer holds the 50 largest files.
    fn insights(&self) -> &Insights;
    /// Ask for the insights again (DW-0783c, Try again): the page loads (DW-0783b).
    fn reload_insights(&mut self);
    /// Bandwidth (DW-0785). Engine: the live figures (every 10 s while the pane is open), the
    /// 20 hours of traffic kept on this PC, each device's heartbeat, the two limits, the
    /// metered switch, and where the speed test stands. Unanswered: the empty pane.
    fn bandwidth(&self) -> Bandwidth {
        Bandwidth::default()
    }
    /// Limit a direction to so many megabits per second on this PC, or not at all. It
    /// applies straight away and stays until changed (DW-0785c).
    fn set_speed_limit(&mut self, _direction: Direction, _mbps: Option<u32>) {}
    /// `true` where something detects a metered network and honours the switch. `false` (the default): "Sync on
    /// metered connections" is not drawn.
    fn metered_control(&self) -> bool {
        false
    }
    /// Sync on networks Windows marks as metered, or wait on them (DW-0785f).
    fn set_sync_on_metered(&mut self, _on: bool) {}
    /// Start the speed test against Beebeeb's own servers; one test at a time (DW-0786).
    fn run_speed_test(&mut self) {}
    /// The engine's host says where the speed test stands now: each step as it starts, the
    /// result, or the failure (DW-0786 build note). The shell passes it on.
    fn speed_test_reported(&mut self, _now: SpeedTest) {}
    /// Whether the window is on screen, said before every [`Self::pump`]: what reads the whole file list waits while the
    /// window is closed to the tray.
    fn window_shown(&mut self, _shown: bool) {}
    /// Called at the start of a frame with the window's clock, for what arrives between
    /// presses (the speed test's steps). Answers (something changed, more is coming: draw
    /// again soon).
    fn pump(&mut self, _seconds: f64) -> (bool, bool) {
        (false, false)
    }
    /// Diagnostics (DW-0790). Engine: the app's own CPU, memory and transfer rates, sampled
    /// every 2 seconds only while the page is open, and where the last export ended.
    fn diagnostics(&self) -> super::diagnostics::Diagnostics {
        super::diagnostics::Diagnostics::default()
    }
    /// Save a support bundle, show it in File Explorer and open a draft to support (DW-0790b):
    /// `diagnostics().bundle` then says where the file is, or why there is none. Called once
    /// per press of Export… or "Save and write email"; never by showing a page.
    ///
    /// **The privacy contract a source must keep** (the page promises it in words, DW-0790):
    /// - The bundle holds what the engine's `support_bundle_api::HOLDS` says, and nothing else: the build, the
    ///   system, what the app was doing in words, the queue counts, an error code, the last error message and the
    ///   last lines of the app's own log.
    /// - It never holds: a file or folder name beyond what the log holds, a path, the account's email address, a
    ///   device name, a key or any key material, a sign-in or session token, the master key, a recovery word.
    /// - Every string goes through the engine's export redaction
    ///   (`beebeeb_engine::diagnostic_redaction`) BEFORE anything is written to disk: the file
    ///   on disk is already the redacted one, there is no unredacted copy to clean up.
    /// - Nothing is sent anywhere: no upload, no request. The file stays on this PC; the
    ///   draft names the file, never its folder, and the person attaches it themselves.
    /// - `Bundle::Failed`'s reason is shown on the page as given: it must be a fixed sentence
    ///   or a redacted one, never an OS error with a path in it.
    fn export_bundle(&mut self) {}
    /// [`Self::export_bundle`] with a crash record attached (`shell::crash_notice`'s Send a report): a source that
    /// saves a bundle puts the record into it and deletes the record file once saved. Default: the bundle alone.
    fn export_bundle_with_crash(&mut self, _record: crate::log_file::crash::CrashRecord) {
        self.export_bundle();
    }
    /// "Show in File Explorer" on the banner (w17-settings-places): show the file of the last `Bundle::Saved`.
    /// `false`: there is none, or it could not be shown.
    fn reveal_bundle(&mut self) -> bool {
        false
    }
    /// A dialog that opens fresh (Report a problem) starts with no export's answer on it: an earlier one is forgotten,
    /// unless an export is still out.
    fn forget_bundle(&mut self) {}
    /// "Choose photo" in Thumbnails and previews: the OS's photo picker, then the pick measured on this PC (the
    /// pane's sample follows). A source with no previews does nothing.
    fn choose_photo(&mut self) {}
    /// Keep on this PC (DW-0784). Engine: the folder tree with sizes and the kept set
    /// (the same thing as Available offline for folders). Until a source answers: not loaded.
    fn keep(&self) -> super::keep::Keep {
        super::keep::Keep::Failed
    }
    /// Load the folder list again (DW-0784c, Try again).
    fn reload_keep(&mut self) {}
    /// Keep on this PC opened: a source that has to read the whole file list for its tree reads it now, and not before.
    fn keep_opened(&mut self) {}
    /// A folder list landed since the last call. Taken once.
    fn keep_landed(&mut self) -> bool {
        false
    }
    /// What the person changed in Keep on this PC, and nothing else: `keep` are the folders
    /// newly kept (each with everything in it, also what is added later), `release` the
    /// folders newly NOT kept (their downloaded copies leave this PC). Top-most ids only.
    ///
    /// A source must treat this as a change to those folders alone. Every folder that is in
    /// neither list stays exactly as it is: the dialog's tree may have been partial (folders
    /// not loaded) or stale (kept on another device meanwhile), so the lists are never "the
    /// whole kept set". Releasing a folder inside a kept folder releases that folder only:
    /// files directly in the folder above, and its other folders, stay on this PC.
    /// Nothing is deleted from Beebeeb; a change that has not uploaded yet stays until it has.
    /// Never called with both lists empty.
    fn apply_keep(&mut self, _keep: &[String], _release: &[String]) {}
    /// Thumbnails and previews (DW-0744). Engine: the preview setting, the sample's measured
    /// weights, what previews use of the account and of this PC. Until a source answers:
    /// unavailable, and the pane draws no value.
    fn photo_previews(&self) -> super::previews::PhotoPreviews {
        super::previews::PhotoPreviews::Unavailable
    }
    /// Make previews for photos, or not.
    fn set_photo_previews(&mut self, _on: bool) {}
    /// What all previews would take of the account's storage at this size and format
    /// ("1.6 GB"), where the engine can estimate it (DW-0744b).
    fn previews_cost(
        &self,
        _size: super::previews::PreviewSize,
        _format: super::previews::PreviewFormat,
    ) -> Option<String> {
        None
    }
    /// Store the size and format and make the previews again in the background; the old
    /// ones stay until the new ones have uploaded (DW-0744b, Apply).
    fn apply_previews(&mut self, _size: super::previews::PreviewSize, _format: super::previews::PreviewFormat) {}
    /// Make every preview again at the stored size and format (DW-0744, Rebuild previews).
    fn rebuild_previews(&mut self) {}
    /// Read Thumbnails and previews again after a failed read (its Try again).
    fn reload_previews(&mut self) {}
    /// "Make missing thumbnails" (drive-complete-RS-d). `None`: no source, the row is not drawn.
    fn thumbnail_repair(&self) -> Option<super::previews::ThumbRepairView> {
        None
    }
    /// Start "Make missing thumbnails".
    fn start_thumbnail_repair(&mut self) {}
    /// Stop it: no new file is begun.
    fn stop_thumbnail_repair(&mut self) {}
}

/// The board's sample content for Drive's settings panes.
pub struct BoardDrive {
    /// Diagnostics and Keep on this PC (lane settings-rest).
    more: super::more::BoardMore,
    /// Thumbnails and previews (lane settings-photo-previews).
    photo: super::previews::BoardPreviews,
    storage: Storage,
    insights: Insights,
    sync: SyncPane,
    bandwidth: BoardBandwidth,
    /// Controls this board source does not draw (tests: the engine source's choices on a Mac).
    hidden: Vec<Control>,
    /// What the last Free up space freed, said once.
    said: Option<String>,
}

impl Default for BoardDrive {
    fn default() -> Self {
        Self::new()
    }
}

impl BoardDrive {
    pub fn new() -> Self {
        let large = |path: &str, shown: &str, kind: &str, size: &str| LargeFile {
            id: path.into(),
            path: path.into(),
            shown: shown.into(),
            kind: kind.into(),
            size: size.into(),
        };
        let same = |path: &str, kind: &str, size: &str| large(path, path, kind, size);
        Self {
            more: super::more::BoardMore::new(),
            photo: super::previews::BoardPreviews::new(),
            storage: Storage {
                used: "240 GB".into(),
                total: "1 TB".into(),
                shares: [0.216, 0.024],
                kinds: vec![
                    (UseKind::Photos, "Photos and videos", "216 GB".into()),
                    (UseKind::Files, "Files", "19.5 GB".into()),
                    (UseKind::Previews, "Thumbnails and previews", "3.1 GB".into()),
                ],
                trash: "240 MB".into(),
                downloaded: KeptOnPc {
                    used: "18.4 GB".into(),
                    limit: Limit {
                        gb: 50,
                        min_gb: 1,
                        max_gb: 372,
                        at: 0.13,
                        says: concat!("Using 18.4 GB now, 372 GB free on ", beebeeb_engine::device_word!(), ". Files you open are kept here so they open faster. Over the limit, the oldest are removed. Available offline files don't count.").into(),
                    },
                },
                previews: KeptOnPc {
                    used: "3.1 GB".into(),
                    limit: Limit {
                        gb: 20,
                        min_gb: 1,
                        max_gb: 93,
                        at: 0.20,
                        says: concat!("All 2,431 photos fit, about 3.1 GB. Over the limit, the oldest are removed from ", beebeeb_engine::device_word!(), " and download again when needed. They stay in Beebeeb.").into(),
                    },
                },
                offline: "1.4 GB".into(),
            },
            sync: SyncPane {
                progress: None,
                in_explorer: true,
                finder_ready: false,
                status_on_files: true,
                repair: Repair::Idle,
                status: SyncStatus::Running("Up to date · last change 2 min ago".into()),
                open_at_login: true,
                downloaded: "18.4 GB".into(),
                limit_gb: 50,
                offline: "3 items · 1.4 GB".into(),
                not_uploaded: Some((4, "12 MB".into())),
            },
            insights: Insights::Ready(Box::new(InsightsData {
                used: "240 GB".into(),
                total: "1 TB".into(),
                plan: "Beebeeb plan · 1 TB".into(),
                share: 0.24,
                used_says: "24% used".into(),
                free_says: "784 GB free".into(),
                totals: "4,424 files · 240 GB".into(),
                kinds: vec![
                    KindShare {
                        name: "Media".into(),
                        says: "221.6 GB · 3,140 files".into(),
                        share: 1.0,
                    },
                    KindShare {
                        name: "Documents".into(),
                        says: "13.9 GB · 1,032 files".into(),
                        share: 0.063,
                    },
                    KindShare {
                        name: "Other".into(),
                        says: "4.5 GB · 252 files".into(),
                        share: 0.02,
                    },
                ],
                largest_says: "top 50".into(),
                largest: vec![
                    same("Backups/Anna's iPhone/Photos/2026/IMG_4410.MOV", "Media", "4.2 GB"),
                    same("Shoot selects/Harbourlight/MVI_0087.mov", "Media", "3.8 GB"),
                    large(
                        "Backups/Anna-Laptop/Documents/Archive 2024.zip",
                        "Backups/Anna's…ook Pro/Documents/Archive 2024.zip",
                        "Other",
                        "2.6 GB",
                    ),
                    same("Lisbon trip/Day 2/DJI_0412.mp4", "Media", "1.9 GB"),
                    same("Shoot selects/Raw/A001_C014.braw", "Media", "1.2 GB"),
                    large(
                        "Backups/Anna-Laptop/Desktop/Screen recording 14 Oct.mov",
                        "Backups/Anna's…esktop/Screen recording 14 Oct.mov",
                        "Media",
                        "940 MB",
                    ),
                    same("Documents/Taxes/2025 receipts.pdf", "Documents", "212 MB"),
                ],
                more: Some(("And 43 more, down to ".into(), "48 MB".into())),
            })),
            bandwidth: BoardBandwidth::default(),
            hidden: Vec::new(),
            said: None,
        }
    }

    /// The sync pane's facts, changed by `change` (the scenes of Sync and Finder).
    pub fn with_sync(mut self, change: impl FnOnce(&mut SyncPane)) -> Self {
        change(&mut self.sync);
        self
    }

    /// The last repair did not finish (DW-0746d).
    pub fn with_repair_failed(mut self) -> Self {
        self.sync.repair = Repair::Failed;
        self
    }

    /// The source does not draw `control` (as the engine source on a Mac).
    pub fn without(mut self, control: Control) -> Self {
        self.hidden.push(control);
        self
    }

    /// Sync stands as `status` says.
    #[cfg(test)]
    #[cfg(all(test, target_os = "macos"))]
    pub fn with_sync_status(mut self, status: SyncStatus) -> Self {
        self.sync.status = status;
        self
    }

    /// Sync waits on a metered connection (DW-0746e).
    pub fn with_metered_wait(mut self) -> Self {
        self.sync.status = SyncStatus::WaitingMetered(
            concat!(
                "Waiting · ",
                beebeeb_engine::device_word!(),
                " is on a metered connection · 7 changes wait"
            )
            .into(),
        );
        self.bandwidth = self.bandwidth.metered_wait();
        self
    }

    /// The speed test `seconds` after Run test, standing still there (DW-0786, b, c, d).
    pub fn with_speed_test_at(mut self, seconds: f64) -> Self {
        self.bandwidth = self.bandwidth.test_at(seconds);
        self
    }

    /// This PC cannot reach Beebeeb: a speed test ends in the failure (DW-0786d).
    pub fn with_beebeeb_unreachable(mut self) -> Self {
        self.bandwidth = self.bandwidth.unreachable();
        self
    }

    /// Bandwidth with nothing moving (DW-0785b).
    pub fn with_bandwidth_idle(mut self) -> Self {
        self.bandwidth = self.bandwidth.idle();
        self
    }

    /// Bandwidth right after sign-in: nothing recorded yet (DW-0785e).
    pub fn with_no_traffic_recorded(mut self) -> Self {
        self.bandwidth = self.bandwidth.new_pc();
        self
    }

    /// A support bundle was just saved (DW-0790b).
    pub fn with_bundle_saved(mut self) -> Self {
        self.more.diagnostics.bundle = super::more::BoardMore::board_bundle();
        self
    }

    /// Where an export ended, for the states the board gives as rules (DW-0790b).
    #[cfg(test)]
    pub fn with_bundle(mut self, bundle: super::diagnostics::Bundle) -> Self {
        self.more.diagnostics.bundle = bundle;
        self
    }

    /// Keep on this PC in another state (DW-0784c: `Keep::Failed`; DW-0784d: no folders).
    pub fn with_keep(mut self, keep: super::keep::Keep) -> Self {
        self.more.keep = keep;
        self
    }

    /// Storage insights in another state (DW-0783b, c, d).
    pub fn with_insights(mut self, insights: Insights) -> Self {
        self.insights = insights;
        self
    }
}

impl DriveSettings for BoardDrive {
    fn metered_control(&self) -> bool {
        !self.hidden.contains(&Control::SyncOnMetered)
    }
    fn shows(&self, control: Control) -> bool {
        !self.hidden.contains(&control)
    }
    fn storage(&self) -> Storage {
        self.storage.clone()
    }
    fn set_limit(&mut self, which: Kept, gb: u32) {
        let limit = match which {
            Kept::Downloaded => &mut self.storage.downloaded.limit,
            Kept::Previews => &mut self.storage.previews.limit,
        };
        // Downloaded files' 0 is no limit.
        if which == Kept::Downloaded && gb == 0 {
            (limit.gb, limit.at) = (0, 0.0);
            return;
        }
        limit.at = limit.at_for(gb);
        limit.gb = gb.clamp(limit.min_gb, limit.max_gb);
    }
    fn take_said(&mut self) -> Option<String> {
        self.said.take()
    }
    fn clear(&mut self, which: Kept) {
        match which {
            Kept::Downloaded => {
                let freed = std::mem::replace(&mut self.storage.downloaded.used, "0 GB".into());
                self.said = Some(format!("Freed {freed} on {}", beebeeb_engine::device_word!()));
            }
            Kept::Previews => self.storage.previews.used = "0 GB".into(),
        }
    }
    fn sync(&self) -> SyncPane {
        SyncPane {
            downloaded: self.storage.downloaded.used.clone(),
            limit_gb: self.storage.downloaded.limit.gb,
            ..self.sync.clone()
        }
    }
    fn set_status_on_files(&mut self, on: bool) {
        self.sync.status_on_files = on;
    }
    fn set_open_at_login(&mut self, on: bool) {
        self.sync.open_at_login = on;
    }
    fn set_paused(&mut self, paused: bool) {
        self.sync.status = if paused {
            SyncStatus::Paused
        } else {
            SyncStatus::Running("Up to date · last change 2 min ago".into())
        };
    }
    fn sync_anyway(&mut self) {
        self.sync.status = SyncStatus::Running("Syncing on this connection".into());
        self.bandwidth.sync_anyway();
    }
    fn repair(&mut self) {
        self.sync.repair = Repair::Running;
    }
    fn turn_off_explorer(&mut self) {
        self.sync.in_explorer = false;
        self.sync.not_uploaded = None;
    }
    fn insights(&self) -> &Insights {
        &self.insights
    }
    fn reload_insights(&mut self) {
        self.insights = Insights::Loading;
    }
    fn bandwidth(&self) -> Bandwidth {
        self.bandwidth.bandwidth()
    }
    fn set_speed_limit(&mut self, direction: Direction, mbps: Option<u32>) {
        self.bandwidth.set_limit(direction, mbps);
    }
    fn set_sync_on_metered(&mut self, on: bool) {
        let waited = self.bandwidth.waiting_metered();
        self.bandwidth.set_sync_on_metered(on);
        // Sync resumes at once (DW-0785f), and waits again when the switch goes back off.
        if waited && !self.bandwidth.waiting_metered() {
            self.sync.status = SyncStatus::Running("Up to date · last change 2 min ago".into());
        } else if !waited && self.bandwidth.waiting_metered() {
            self.sync.status = SyncStatus::WaitingMetered(
                concat!(
                    "Waiting · ",
                    beebeeb_engine::device_word!(),
                    " is on a metered connection · 7 changes wait"
                )
                .into(),
            );
        }
    }
    fn run_speed_test(&mut self) {
        self.bandwidth.run_test();
    }
    fn speed_test_reported(&mut self, now: SpeedTest) {
        self.bandwidth.report_test(now);
    }
    fn pump(&mut self, seconds: f64) -> (bool, bool) {
        self.bandwidth.pump(seconds)
    }
    fn diagnostics(&self) -> super::diagnostics::Diagnostics {
        self.more.diagnostics.clone()
    }
    fn export_bundle(&mut self) {
        self.more.diagnostics.bundle = super::more::BoardMore::board_bundle();
    }
    fn forget_bundle(&mut self) {
        self.more.diagnostics.bundle = super::diagnostics::Bundle::None;
    }
    fn keep(&self) -> super::keep::Keep {
        self.more.keep.clone()
    }
    fn reload_keep(&mut self) {
        self.more.keep = super::keep::Keep::Ready {
            folders: super::more::board_folders(),
            total_mb: super::more::BOARD_TOTAL_MB,
        };
    }
    fn apply_keep(&mut self, keep: &[String], release: &[String]) {
        self.more.apply_keep(keep, release);
    }
    fn photo_previews(&self) -> super::previews::PhotoPreviews {
        super::previews::PhotoPreviews::Ready(self.photo.previews.clone())
    }
    fn set_photo_previews(&mut self, on: bool) {
        self.photo.previews.on = on;
    }
    fn previews_cost(
        &self,
        size: super::previews::PreviewSize,
        format: super::previews::PreviewFormat,
    ) -> Option<String> {
        self.photo.cost(size, format)
    }
    fn apply_previews(&mut self, size: super::previews::PreviewSize, format: super::previews::PreviewFormat) {
        self.photo.apply(size, format);
    }
}

/// The board's content, held by a build that ships before the engine lane wires these panes:
/// `wired()` is `false`, so no pane ever draws a value of it.
pub struct UnwiredDrive(BoardDrive);

impl UnwiredDrive {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self(BoardDrive::new())
    }
}

impl DriveSettings for UnwiredDrive {
    fn wired(&self, _pane: super::Pane) -> bool {
        false
    }
    fn storage(&self) -> Storage {
        self.0.storage()
    }
    fn set_limit(&mut self, _: Kept, _: u32) {}
    fn clear(&mut self, _: Kept) {}
    fn sync(&self) -> SyncPane {
        self.0.sync()
    }
    fn set_status_on_files(&mut self, _: bool) {}
    fn set_open_at_login(&mut self, _: bool) {}
    fn set_paused(&mut self, _: bool) {}
    fn sync_anyway(&mut self) {}
    fn repair(&mut self) {}
    fn turn_off_explorer(&mut self) {}
    fn insights(&self) -> &Insights {
        static NOTHING: Insights = Insights::Loading;
        &NOTHING
    }
    fn reload_insights(&mut self) {}
}

/// What Drive's settings panes start on: the board's sample content in a development build,
/// nothing in a build that ships (as `source::first`).
pub fn first(dev_build: bool) -> Box<dyn DriveSettings> {
    if dev_build {
        Box::new(BoardDrive::new())
    } else {
        Box::new(UnwiredDrive(BoardDrive::new()))
    }
}
