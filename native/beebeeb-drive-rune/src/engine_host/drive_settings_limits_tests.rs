//! This PC's transfer limits and the Bandwidth read on the engine adapter: a limit goes to the engine under the
//! session of the press and is shown as the engine holds it afterwards, a press under an earlier session changes
//! nothing and says so, nothing is read before the pane opens, nothing is handed out while locked, and the traffic
//! is the signed-in account's own.

use super::*;

fn open_bandwidth(fake: &Arc<Fake>) -> EngineDriveSettings<Fake> {
    let mut source = source(fake, Arc::new(FakePlatform::default()));
    source.opened(Pane::Bandwidth);
    settle(&mut source);
    source
}

fn upload(kib: u64) -> TransferLimitsChange {
    TransferLimitsChange {
        upload_kib_per_s: Some(kib),
        ..TransferLimitsChange::default()
    }
}

#[test]
fn bandwidth_is_read_when_its_pane_opens_never_at_launch() {
    let fake = Fake::new();
    *fake.limits.lock().unwrap() = TransferLimits {
        upload_kib_per_s: kib_per_s(Some(8)),
        download_kib_per_s: 0,
        downloaded_copies_bytes: 0,
    };
    let mut source = source(&fake, Arc::new(FakePlatform::default()));
    assert_eq!(
        fake.limit_reads.load(Ordering::SeqCst),
        0,
        "no read for a pane nobody opened"
    );
    let before = source.bandwidth();
    assert_eq!(
        Bandwidth { now: String::new(), upload: Default::default(), download: Default::default(), ..before.clone() },
        Bandwidth::default(),
        "and no limit, history or switch value before the read"
    );
    assert_eq!(before.now, "Nothing is moving", "Right now reads the engine's rate: none recorded, nothing moves");

    source.opened(Pane::Bandwidth);
    settle(&mut source);
    assert_eq!(fake.limit_reads.load(Ordering::SeqCst), 1);
    let pane = source.bandwidth();
    assert_eq!((pane.upload_limit, pane.download_limit), (Some(8), None));
    // No devices card, and no transfer recorded: nothing moves.
    assert!(pane.devices.is_empty() && pane.now == "Nothing is moving" && pane.upload.speed.is_none());
    assert_eq!(pane.test, Default::default());
    assert!(!pane.waiting_metered);
}

#[test]
fn a_speed_limit_goes_to_the_engine_and_the_pane_shows_what_the_engine_holds() {
    let fake = Fake::new();
    let mut source = open_bandwidth(&fake);
    source.set_speed_limit(Direction::Upload, Some(10));
    settle(&mut source);
    assert_eq!(*fake.limit_changes.lock().unwrap(), [upload(1_220)]);
    assert_eq!(source.take_toast(), None);
    assert_eq!(source.bandwidth().upload_limit, Some(10));
    assert_eq!(
        source.bandwidth().download_limit,
        None,
        "the other direction is not touched"
    );

    source.set_speed_limit(Direction::Download, Some(50));
    source.set_speed_limit(Direction::Upload, None);
    settle(&mut source);
    let changes = fake.limit_changes.lock().unwrap().clone();
    assert_eq!(
        changes[1..],
        [
            TransferLimitsChange {
                download_kib_per_s: Some(6_103),
                ..TransferLimitsChange::default()
            },
            upload(0),
        ]
    );
    let pane = source.bandwidth();
    assert_eq!((pane.upload_limit, pane.download_limit), (None, Some(50)));
}

/// The stamp is the session at the press, read on the window's thread: a job that waits behind another while the
/// session moves on is refused by the engine, said in the toast, and the pane shows the limit the file still holds.
#[test]
fn a_limit_pressed_under_an_earlier_session_changes_nothing_and_says_so() {
    let fake = Fake::new();
    let mut source = open_bandwidth(&fake);
    // Hold the worker in a read of what this PC holds, so the press waits in the queue.
    fake.after_read.arm_at(fake.after_read.passes.load(Ordering::SeqCst) + 1);
    source.read_sizes_again();
    fake.after_read.reached();
    source.set_speed_limit(Direction::Upload, Some(10));
    // A lock and an unlock of the same account: the engine's session moved on, the account did not.
    fake.session.fetch_add(1, Ordering::SeqCst);
    assert_eq!(source.bandwidth().upload_limit, Some(10), "the choice shows at the press");
    fake.after_read.release();
    settle(&mut source);
    assert!(fake.limit_changes.lock().unwrap().is_empty(), "nothing was written");
    assert_eq!(source.take_toast(), Some(LIMIT_FAILED));
    assert_eq!(
        source.bandwidth().upload_limit,
        None,
        "the pane shows what the file holds"
    );

    // The same press under the session that is current: taken.
    source.set_speed_limit(Direction::Upload, Some(10));
    settle(&mut source);
    assert_eq!(*fake.limit_changes.lock().unwrap(), [upload(1_220)]);
    assert_eq!(source.take_toast(), None);
}

#[test]
fn the_limit_on_downloaded_copies_goes_to_the_engine_and_previews_do_not_touch_it() {
    let fake = Fake::new();
    let mut source = source(&fake, Arc::new(FakePlatform::default()));
    source.set_limit(Kept::Previews, 5);
    settle(&mut source);
    assert!(
        fake.limit_changes.lock().unwrap().is_empty(),
        "previews have their own store, not the transfer limits"
    );
    assert_eq!(source.take_toast(), Some(LIMIT_FAILED), "this engine has no store: said");
    source.set_limit(Kept::Downloaded, 20);
    settle(&mut source);
    assert_eq!(
        *fake.limit_changes.lock().unwrap(),
        [TransferLimitsChange {
            downloaded_copies_bytes: Some(20 * GB),
            ..TransferLimitsChange::default()
        }]
    );
    assert_eq!(source.take_toast(), None);
}

/// The fake engine with a preview store: a cap, what it holds, and the calls made on it.
struct Stored {
    fake: Arc<Fake>,
    cap: Mutex<u64>,
    held: Mutex<u64>,
    caps: Mutex<Vec<u64>>,
    clears: AtomicUsize,
    /// The settings file's limit on downloaded copies (0: none), the Beebeeb folder's disk's free space, and what
    /// Free up space answers.
    download_limit: Mutex<i64>,
    disk_free: Mutex<Option<u64>>,
    freed: Mutex<Result<u64, String>>,
}

impl DriveEngine for Stored {
    fn view(&self) -> SyncView {
        self.fake.view()
    }
    fn account(&self) -> Option<String> {
        self.fake.account()
    }
    fn local_state<T>(&self, read: impl FnOnce(&StateDb) -> T) -> Result<T, LocalStateRefused> {
        self.fake.local_state(read)
    }
    fn storage_info(&self) -> Result<(i64, i64), String> {
        self.fake.storage_info()
    }
    fn trash_count(&self, s: SessionGeneration) -> Result<u64, String> {
        self.fake.trash_count(s)
    }
    fn set_paused(&self, p: bool) -> Result<(), String> {
        self.fake.set_paused(p)
    }
    fn syncing(&self) -> bool {
        self.fake.syncing()
    }
    fn set_kept(&self, id: &str, kept: bool) -> Result<(), String> {
        self.fake.set_kept(id, kept)
    }
    fn free_up_space(&self) -> Result<u64, String> {
        self.fake.free_up_space()?;
        self.freed.lock().unwrap().clone()
    }
    fn local_settings(&self) -> Result<(i64, bool), String> {
        Ok((*self.download_limit.lock().unwrap(), true))
    }
    fn sync_disk_free(&self) -> Option<u64> {
        *self.disk_free.lock().unwrap()
    }
    fn session(&self) -> SessionGeneration {
        DriveEngine::session(&*self.fake)
    }
    fn limits(&self) -> Result<TransferLimits, String> {
        self.fake.limits()
    }
    fn set_limits(&self, s: SessionGeneration, c: TransferLimitsChange) -> Result<TransferLimits, String> {
        self.fake.set_limits(s, c)
    }
    fn repair_explorer(&self, s: SessionGeneration) -> Result<(), ExplorerChangeRefused> {
        self.fake.repair_explorer(s)
    }
    fn turn_off_explorer(&self, s: SessionGeneration) -> Result<(), ExplorerChangeRefused> {
        self.fake.turn_off_explorer(s)
    }
    fn speed_step(
        &self,
        s: SessionGeneration,
        step: SpeedStep,
        progress: &(dyn Fn(u32, u32) + Sync),
    ) -> Result<SpeedFigure, AccountCallError> {
        self.fake.speed_step(s, step, progress)
    }
    fn export_bundle(&self, s: SessionGeneration, host: &HostFacts) -> Result<SavedBundle, BundleRefused> {
        self.fake.export_bundle(s, host)
    }
    fn preview_store_usage(&self, _s: SessionGeneration) -> Option<(u64, u64)> {
        Some((*self.held.lock().unwrap(), *self.cap.lock().unwrap()))
    }
    fn preview_cap_range(&self) -> (u64, u64) {
        (GIB, 40 * GIB)
    }
    fn set_preview_cap(&self, _s: SessionGeneration, cap: u64) -> Result<(), String> {
        self.caps.lock().unwrap().push(cap);
        *self.cap.lock().unwrap() = cap;
        let mut held = self.held.lock().unwrap();
        *held = (*held).min(cap);
        Ok(())
    }
    fn clear_previews(&self, _s: SessionGeneration) -> Result<(), String> {
        self.clears.fetch_add(1, Ordering::SeqCst);
        *self.held.lock().unwrap() = 0;
        Ok(())
    }
}

const GIB: u64 = 1024 * 1024 * 1024;

fn stored_source() -> (Arc<Stored>, EngineDriveSettings<Stored>) {
    let engine = Arc::new(Stored {
        fake: Fake::new(),
        cap: Mutex::new(20 * GIB),
        held: Mutex::new(8 * GIB),
        caps: Mutex::new(Vec::new()),
        clears: AtomicUsize::new(0),
        download_limit: Mutex::new(50 * GB),
        disk_free: Mutex::new(Some(372 * GB as u64)),
        freed: Mutex::new(Ok(0)),
    });
    let mut source = EngineDriveSettings::new(engine.clone(), Arc::new(FakePlatform::default()));
    source.opened(Pane::Storage);
    settle_stored(&mut source);
    (engine, source)
}

fn settle_stored(source: &mut EngineDriveSettings<Stored>) {
    source.pump(0.0);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !source.idle() {
        source.pump(0.0);
        assert!(Instant::now() < deadline, "the worker did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
    source.pump(0.0);
}

#[test]
fn the_previews_row_shows_the_store_and_save_sets_its_cap_and_clear_empties_it() {
    let (engine, mut source) = stored_source();
    assert!(source.shows(Control::PreviewsRow), "the store answers: the row shows");
    let row = source.storage().previews;
    assert_eq!(row.used, "8 GB");
    assert_eq!((row.limit.gb, row.limit.min_gb, row.limit.max_gb), (20, 1, 40));

    source.set_limit(Kept::Previews, 5);
    settle_stored(&mut source);
    assert_eq!(*engine.caps.lock().unwrap(), [5 * GIB]);
    assert!(engine.fake.limit_changes.lock().unwrap().is_empty());
    let row = source.storage().previews;
    assert_eq!((row.used.as_str(), row.limit.gb), ("5 GB", 5), "the figure drops under the new cap");
    assert_eq!(source.take_toast(), None);

    source.clear(Kept::Previews);
    settle_stored(&mut source);
    assert_eq!(engine.clears.load(Ordering::SeqCst), 1);
    assert_eq!(source.storage().previews.used, "0 B");
    assert_eq!(source.take_toast(), None);
}

#[test]
fn the_previews_row_stays_out_while_the_store_does_not_answer() {
    let fake = Fake::new();
    let source = source(&fake, Arc::new(FakePlatform::default()));
    assert!(!source.shows(Control::PreviewsRow));
}

#[test]
fn a_locked_vault_hands_out_no_limit_and_takes_no_change() {
    let fake = Fake::new();
    *fake.limits.lock().unwrap() = TransferLimits {
        upload_kib_per_s: kib_per_s(Some(8)),
        ..TransferLimits::default()
    };
    let mut source = open_bandwidth(&fake);
    assert_eq!(source.bandwidth().upload_limit, Some(8));
    fake.view.lock().unwrap().gate = GateState::Locked;
    assert_eq!(source.bandwidth(), Bandwidth::default(), "at once, before any pump");
    source.set_speed_limit(Direction::Upload, Some(1));
    source.set_limit(Kept::Downloaded, 1);
    settle(&mut source);
    assert!(fake.limit_changes.lock().unwrap().is_empty());
    assert_eq!(source.take_toast(), Some(CHANGE_LOCKED));
    assert_eq!(source.bandwidth(), Bandwidth::default());
}

#[test]
fn the_traffic_is_the_signed_in_accounts_own_last_20_hours() {
    let fake = Fake::new();
    let now = chrono::Utc::now().timestamp();
    let db = fake.db();
    db.insert_bandwidth_sample(now - 5 * 60, 30_000_000, 2_000_000, 60)
        .unwrap();
    db.insert_bandwidth_sample(now - 6 * 60, 20_000_000, 0, 60).unwrap();
    db.insert_bandwidth_sample(now - 19 * 3_600 - 55 * 60, 0, 150_000_000, 60)
        .unwrap();
    db.insert_bandwidth_sample(now - 30 * 3_600, 900_000_000, 900_000_000, 60)
        .unwrap();
    let source = open_bandwidth(&fake);
    let history = source.bandwidth().history;
    assert_eq!(history.up_mb.len(), 60);
    assert_eq!(history.down_mb.len(), 60);
    assert_eq!(history.bucket_minutes, 20);
    assert_eq!(history.up_mb[59], 50.0, "the last 20 minutes");
    assert_eq!(history.down_mb[59], 2.0);
    assert_eq!(history.down_mb[0], 150.0, "the first 20 minutes");
    assert_eq!(history.up_total, "50 MB", "nothing older than 20 hours is counted");
    assert_eq!(history.down_total, "152 MB");
    assert_eq!(history.top_mb, 200.0);

    // Another account on this PC: the limits are this PC's, the traffic is not theirs to see.
    *fake.account.lock().unwrap() = Some("other@beebeeb.io".into());
    let mut source = source;
    settle(&mut source);
    let other = source.bandwidth();
    assert_eq!(other.history, History::default(), "no traffic held across the account change");
    assert_eq!((other.upload_limit, other.download_limit), (None, None), "no limit held across it");
    assert_eq!(other.now, "Nothing is moving");
    source.opened(Pane::Bandwidth);
    settle(&mut source);
    assert!(
        source.bandwidth().history.is_empty(),
        "never the first account's traffic"
    );
}

#[test]
fn history_of_puts_each_sample_in_its_20_minutes() {
    use chrono::TimeZone;
    let now = chrono::Local.with_ymd_and_hms(2026, 11, 14, 9, 30, 0).single().unwrap();
    let at = now.timestamp();
    assert_eq!(history_of(&[], now), History::default(), "nothing recorded yet");
    let sample = |ago: i64, up: u64, down: u64| BandwidthSample {
        sampled_at: at - ago,
        up_bytes: up,
        down_bytes: down,
        period_secs: 60,
    };
    let history = history_of(
        &[
            sample(1, 1_000_000, 0),
            sample(20 * 60 + 1, 0, 3_000_000),
            sample(20 * 3_600, 5_000_000, 0),
            sample(20 * 3_600 + 1, 7_000_000, 7_000_000),
            sample(-60, 9_000_000, 9_000_000),
        ],
        now,
    );
    assert_eq!(history.up_mb[59], 1.0);
    assert_eq!(history.down_mb[58], 3.0);
    assert_eq!(history.up_mb[0], 5.0, "the window's first second");
    assert_eq!(history.up_total, "6 MB", "before the window and after now: not counted");
    assert_eq!(history.down_total, "3 MB");
    assert_eq!(history.top_mb, 100.0);
    assert_eq!(history.starts_at, 13 * 60 + 30, "20 hours before 09:30");
    assert_eq!(history.starts_days_ago, 1);
    assert_eq!(history.marks().last().map(String::as_str), Some("Now"));
}

#[test]
fn a_speed_limit_keeps_its_megabits_through_the_engines_unit() {
    assert_eq!(kib_per_s(None), 0);
    assert_eq!(mbps(0), None);
    for limit in 1..=2_000 {
        let stored = kib_per_s(Some(limit));
        assert!(stored > 0, "a limit that was asked for is never no limit");
        assert_eq!(mbps(stored), Some(limit));
    }
    assert_eq!(kib_per_s(Some(10)), 1_220);
}

#[test]
fn bandwidth_pane_shows_the_live_rate_read_from_the_transfer_board() {
    let fake = Fake::new();
    *fake.board.lock().unwrap() = Some((0, 0));
    let mut source = open_bandwidth(&fake);
    assert!(source.bandwidth().upload.speed.is_none(), "nothing moved yet: a dash");

    // An upload moved 20 MB and a download 5 MB in the 10 seconds since the last read. The pump's clock is handed in:
    // read from the machine, the time the test itself takes is part of the 10 seconds and the rate drawn is a little
    // under 500 KB/s on a slow run ("499", the full Windows suite of 11-23).
    *fake.board.lock().unwrap() = Some((20_000_000, 5_000_000));
    let (read_at, ..) = source.totals.expect("the pane's first read holds the board's totals");
    assert_eq!(source.rate_at, Some(read_at), "the read and its totals are stamped with one clock");
    assert!(!source.pump_rate(read_at + Duration::from_secs(1)), "not read again inside 2 seconds");
    assert!(source.pump_rate(read_at + Duration::from_secs(10)));
    let pane = source.bandwidth();
    assert_eq!(pane.upload.speed, Some(("2.0".into(), "MB/s".into())));
    assert_eq!(pane.download.speed, Some(("500".into(), "KB/s".into())));
    assert_eq!(pane.now, "Syncing");
}

#[test]
fn app_activity_shows_the_transfers_the_board_counts() {
    let fake = Fake::new();
    *fake.board.lock().unwrap() = Some((0, 0));
    let mut source = source(&fake, Arc::new(FakePlatform::default()));
    source.opened(Pane::Diagnostics);
    settle(&mut source);
    // `settle` may have taken the first sample already; this one is a minute on.
    let t0 = Instant::now() + Duration::from_secs(60);
    assert!(source.activity_tick(t0), "a sample is due");
    // 20 MB up and 5 MB down moved in the 10 seconds since: the next sample shows them, as Bandwidth does.
    *fake.board.lock().unwrap() = Some((20_000_000, 5_000_000));
    assert!(source.activity_tick(t0 + Duration::from_secs(10)));
    let rows = source.activity.rows();
    assert_eq!(rows[2].now, "2.0 MB/s", "upload");
    assert_eq!(rows[3].now, "500 KB/s", "download");
}

/// Limit for downloaded files: 0 is no limit, and the slider runs from 1 GB to the free space of the disk that holds the
/// Beebeeb folder (A-win-sync-limit: 1 GB to 372 GB). Before: a limit of 0 drew a slider from 1 GB to 1 GB.
#[test]
fn the_download_limit_runs_from_1_gb_to_the_free_space_and_0_is_no_limit() {
    let (engine, mut source) = stored_source();
    let l = source.storage().downloaded.limit;
    assert_eq!((l.gb, l.min_gb, l.max_gb), (50, 1, 372), "50 GB on a slider to the free space");
    assert!(l.says.contains("372 GB free"), "it says what is free: {}", l.says);

    *engine.download_limit.lock().unwrap() = 0;
    source.read_sizes_again();
    settle_stored(&mut source);
    let l = source.storage().downloaded.limit;
    assert_eq!((l.gb, l.min_gb, l.max_gb), (0, 1, 372), "no limit: the range is still 1 GB to the free space");
    assert_eq!(source.sync().limit_gb, 0, "the row says No limit, not 0 GB");

    // A disk with less than a GB free: the range is never one point.
    *engine.disk_free.lock().unwrap() = Some(GB as u64 / 2);
    source.read_sizes_again();
    settle_stored(&mut source);
    let l = source.storage().downloaded.limit;
    assert!(l.max_gb > l.min_gb, "min {} = max {}", l.min_gb, l.max_gb);

    // No limit is stored as 0 through the engine.
    source.set_limit(Kept::Downloaded, 0);
    settle_stored(&mut source);
    assert_eq!(
        engine.fake.limit_changes.lock().unwrap().last().and_then(|c| c.downloaded_copies_bytes),
        Some(0)
    );
}

/// A source with its worker held in a read of the sizes, asked for before any press.
fn stored_and_held() -> (Arc<Stored>, EngineDriveSettings<Stored>) {
    let (engine, mut source) = stored_source();
    let reads = &engine.fake.after_read;
    reads.arm_at(reads.passes.load(Ordering::SeqCst) + 1);
    source.read_sizes_again();
    reads.reached();
    (engine, source)
}

/// The new limit for downloaded files shows at the press, before the worker ran, and stays when sizes read before the
/// press land.
#[test]
fn a_new_download_limit_shows_at_the_press_and_older_sizes_leave_it() {
    let (engine, mut source) = stored_and_held();
    let before = source.on_pc.expect("the sizes were read");
    source.set_limit(Kept::Downloaded, 20);
    assert_eq!(source.storage().downloaded.limit.gb, 20, "at the press");
    assert!(engine.fake.limit_changes.lock().unwrap().is_empty(), "the worker did not run yet");

    // An answer of the job before the press, with the limit of then.
    let older = Tagged {
        generation: source.generation,
        number: source.pressed.downloaded - 1,
        whose: source.seen.1.clone(),
        answer: Answer::OnThisPc(Some(OnThisPc { downloaded: 7 * GIB as i64, ..before })),
    };
    source.answers.send(older).unwrap();
    source.pump(0.0);
    let row = source.storage().downloaded;
    assert_eq!((row.used.as_str(), row.limit.gb), ("7 GB", 20), "the sizes count, the limit of the press stays");

    // The fake's settings file, which the sizes read.
    *engine.download_limit.lock().unwrap() = 20 * GB;
    engine.fake.after_read.release();
    settle_stored(&mut source);
    assert_eq!(source.storage().downloaded.limit.gb, 20);
    assert_eq!(source.take_toast(), None);
}

/// A new limit that the engine refuses goes back to the one that is stored, with its words.
#[test]
fn a_refused_download_limit_goes_back_with_its_words() {
    let (engine, mut source) = stored_and_held();
    source.set_limit(Kept::Downloaded, 20);
    // A lock and an unlock of the same account: the press was made under a session that is over.
    engine.fake.session.fetch_add(1, Ordering::SeqCst);
    assert_eq!(source.storage().downloaded.limit.gb, 20);
    engine.fake.after_read.release();
    settle_stored(&mut source);
    assert!(engine.fake.limit_changes.lock().unwrap().is_empty(), "nothing was written");
    assert_eq!(source.storage().downloaded.limit.gb, 50, "what is stored");
    assert_eq!(source.take_toast(), Some(LIMIT_FAILED));
}

#[test]
fn an_unknown_free_space_still_gives_a_range_and_a_limit_above_it_keeps_its_knob() {
    let l = download_limit(0, 0, None);
    assert!(l.max_gb > l.min_gb && l.min_gb == 1);
    let l = download_limit(500 * GB, 0, Some(100 * GB as u64));
    assert_eq!((l.gb, l.max_gb), (500, 500));
    assert!((l.at - 1.0).abs() < f32::EPSILON);
}

/// Free up space keeps the bytes it freed and says them; with nothing freed it says so, never a success.
#[test]
fn free_up_space_says_the_bytes_it_freed_and_never_success_for_none() {
    let (engine, mut source) = stored_source();
    source.clear(Kept::Downloaded);
    settle_stored(&mut source);
    assert_eq!(source.take_said().as_deref(), Some(NOTHING_FREED), "0 bytes freed: nothing was freed");
    assert_eq!(source.take_toast(), None);
    assert!(!NOTHING_FREED.contains("Freed"));

    *engine.freed.lock().unwrap() = Ok(18_400_000_000);
    source.clear(Kept::Downloaded);
    settle_stored(&mut source);
    assert_eq!(
        source.take_said(),
        Some(concat!("Freed 18.4 GB on ", beebeeb_engine::device_word!()).to_string())
    );
    assert_eq!(source.take_said(), None, "said once");

    *engine.freed.lock().unwrap() = Err("refused".into());
    source.clear(Kept::Downloaded);
    settle_stored(&mut source);
    assert_eq!(source.take_said(), None);
    assert_eq!(source.take_toast(), Some(FREE_UP_FAILED));
}

/// The use is read at an unlock, so Storage's bar shows the moment the page opens; what is worked out from the file
/// list waits for the page. A lock drops them all at once (task 2488).
#[test]
fn storage_figures_are_held_from_the_unlock_and_dropped_at_the_lock() {
    let fake = Fake::new();
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default()));
    fake.view.lock().unwrap().gate = GateState::Locked;
    settle(&mut source);
    assert!(source.storage().used.is_empty());
    fake.view.lock().unwrap().gate = GateState::Ready;
    settle(&mut source);
    // No pane was opened: the use is there already, and the file list was not read.
    let st = source.storage();
    assert_eq!((st.used.as_str(), st.total.as_str()), ("240 GB", "1 TB"));
    assert_eq!(source.insights(), &Insights::Loading);
    assert!(source.sync().downloaded.is_empty());
    assert_eq!(fake.after_read.passes.load(Ordering::SeqCst), 0, "no read of the local state");
    // The page opens: what is held shows at once, before any answer.
    source.opened(Pane::Storage);
    assert_eq!(source.storage().used, "240 GB");
    settle(&mut source);
    assert!(matches!(source.insights(), Insights::Ready(_)), "the rows by type and the largest files");
    assert!(!source.sync().downloaded.is_empty(), "and what this PC holds");

    fake.view.lock().unwrap().gate = GateState::Locked;
    assert!(source.storage().used.is_empty(), "locked: nothing is handed out, even before a pump");
    source.pump(0.0);
    fake.view.lock().unwrap().gate = GateState::Ready;
    assert!(source.storage().used.is_empty(), "nothing of before the lock is kept");
    settle(&mut source);
}

/// A sync that ended works the figures out again for the page that is open, and reads nothing with Settings closed:
/// the page that opens next does.
#[test]
fn a_sync_that_ended_works_the_figures_out_again() {
    use beebeeb_engine::engine_status::State as Reported;
    let fake = Fake::new();
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default()));
    source.opened(Pane::Storage);
    settle(&mut source);
    let before = fake.in_usage.passes.load(Ordering::SeqCst);
    fake.view.lock().unwrap().reported = Some(Reported::Syncing);
    settle(&mut source);
    assert_eq!(fake.in_usage.passes.load(Ordering::SeqCst), before, "nothing while it syncs");
    fake.view.lock().unwrap().reported = Some(Reported::Idle);
    settle(&mut source);
    assert!(fake.in_usage.passes.load(Ordering::SeqCst) > before, "read again once it ended");
    assert_eq!(source.storage().used, "240 GB");

    source.closed();
    let (use_reads, list_reads) = (&fake.in_usage.passes, &fake.after_read.passes);
    let before = (use_reads.load(Ordering::SeqCst), list_reads.load(Ordering::SeqCst));
    for reported in [Reported::Syncing, Reported::Idle] {
        fake.view.lock().unwrap().reported = Some(reported);
        settle(&mut source);
    }
    assert_eq!((use_reads.load(Ordering::SeqCst), list_reads.load(Ordering::SeqCst)), before, "closed: nothing");
    source.opened(Pane::Storage);
    settle(&mut source);
    assert!(list_reads.load(Ordering::SeqCst) > before.1, "the page reads what the sync changed");
}
