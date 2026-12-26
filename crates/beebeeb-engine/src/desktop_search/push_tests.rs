//! The push of the search index to the server (fix-all 2, item 16): against a scripted store that counts every request
//! with the time a clock the test moves says it was made, and refuses the ones a test asks it to.
//!
//! The account is a tenth of `LargeAccount::REFERENCE` (the production account is nine times the reference), and the
//! cap a test uses is scaled with it, so a window of the test carries as many pages of the account as a window of
//! the engine carries of the production account's.
//!
//! Owns: the tests of `push.rs` and `digest.rs`' use by it. Must not: speak HTTP (the store is a fixture).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beebeeb_core::encrypt::decrypt_chunk_raw;
use beebeeb_core::kdf::{MasterKey, derive_search_index_key};
use beebeeb_core::search_index::{DEFAULT_NUM_SHARDS, EncryptedShard, SearchIndex};

use super::push::BULK_DIRTY_BUCKETS;
use super::*;
use crate::api_client::{DesktopApiError, SearchShardRef};
use crate::state_db::{FileEntry, FileStatus, ItemKind, StateDb};

const KEY: [u8; 32] = [9u8; 32];
const WINDOW: Duration = Duration::from_secs(600);

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

/// The names of `n` files as `LargeAccount` makes them: two words, a number, an extension; ids of the real shape.
pub(super) fn reference_names(n: usize) -> Vec<(String, String)> {
    const WORDS: [&str; 12] = [
        "Annual report",
        "Café receipts",
        "Überweisung",
        "invoice",
        "budget",
        "draft",
        "meeting",
        "taxes",
        "contract",
        "scan",
        "notes",
        "holiday",
    ];
    const EXT: [&str; 5] = ["pdf", "docx", "txt", "xlsx", "jpg"];
    (0..n)
        .map(|i| {
            (
                format!("b0000004-0025-4000-8000-{i:012x}"),
                format!("{} {} {i:06}.{}", WORDS[i % 12], WORDS[(i * 7 + 3) % 12], EXT[i % 5]),
            )
        })
        .collect()
}

/// Names a page and a half wide: a few hundred distinct words each, so a bucket of a few hundred files is several pages.
pub(super) fn wide_names(n: usize) -> Vec<(String, String)> {
    (0..n)
        .map(|i| {
            let words: Vec<String> = (0..380).map(|k| format!("t{i}x{k:03}")).collect();
            (format!("b0000005-0025-4000-8000-{i:012x}"), words.join(" "))
        })
        .collect()
}

pub(super) fn records(names: &[(String, String)]) -> BTreeMap<String, LocalSearchRecord> {
    names
        .iter()
        .map(|(id, name)| {
            (
                id.clone(),
                LocalSearchRecord {
                    file_id: id.clone(),
                    name: name.clone(),
                    rel_path: format!("Dir/{name}"),
                    status: "local".into(),
                    size_bytes: 1,
                    modified_at: 1,
                    shared_with_me: false,
                },
            )
        })
        .collect()
}

fn index_of(db: &StateDb, names: &[(String, String)]) -> IncrementalLocalIndex {
    let mut index = IncrementalLocalIndex::new();
    apply(&mut index, db, records(names));
    index
}

/// The files of `db` become `wanted`, and the index follows. Answers what the refresh says changed.
pub(super) fn apply(
    index: &mut IncrementalLocalIndex,
    db: &StateDb,
    wanted: BTreeMap<String, LocalSearchRecord>,
) -> usize {
    let held: BTreeMap<String, String> = db
        .list_files()
        .unwrap()
        .into_iter()
        .map(|f| (f.file_id, f.path))
        .collect();
    let mut batch = db.write_batch(1_000).unwrap();
    for id in held.keys().filter(|id| !wanted.contains_key(*id)) {
        db.delete_file(id).unwrap();
        batch.row_done(|_| {}).unwrap();
    }
    for (id, record) in wanted.into_iter().filter(|(id, r)| held.get(id) != Some(&r.rel_path)) {
        db.upsert_file(&FileEntry {
            file_id: id,
            path: record.rel_path,
            status: FileStatus::Local,
            size_bytes: record.size_bytes,
            modified_at: record.modified_at,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        batch.row_done(|_| {}).unwrap();
    }
    batch.finish().unwrap();
    index.refresh(db).unwrap()
}

/// A clock the test moves.
struct ManualClock {
    start: Instant,
    elapsed: Mutex<Duration>,
}

impl ManualClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            start: Instant::now(),
            elapsed: Mutex::new(Duration::ZERO),
        })
    }
    fn advance(&self, by: Duration) {
        *self.elapsed.lock().unwrap() += by;
    }
    fn elapsed(&self) -> Duration {
        *self.elapsed.lock().unwrap()
    }
}

impl SearchClock for ManualClock {
    fn now(&self) -> Instant {
        self.start + self.elapsed()
    }
}

#[derive(Clone, Debug)]
struct Request {
    at: Duration,
    method: &'static str,
    page: Option<(u32, u32)>,
}

#[derive(Default)]
struct StoreState {
    shards: BTreeMap<(u32, u32), (i64, Vec<u8>)>,
    next_version: i64,
    log: Vec<Request>,
    /// A PUT of this page is answered with this status, as long as the entry is there.
    refusals: BTreeMap<(u32, u32), u16>,
}

/// The server's shard routes as a fixture: versions bumped on every write, nothing conditional, every request logged.
struct ScriptedStore {
    clock: Arc<ManualClock>,
    state: Mutex<StoreState>,
}

impl ScriptedStore {
    fn new(clock: &Arc<ManualClock>) -> Self {
        Self {
            clock: Arc::clone(clock),
            state: Mutex::new(StoreState {
                next_version: 100,
                ..StoreState::default()
            }),
        }
    }

    fn log(&self, method: &'static str, page: Option<(u32, u32)>) {
        let at = self.clock.elapsed();
        self.state.lock().unwrap().log.push(Request { at, method, page });
    }

    fn requests(&self) -> Vec<Request> {
        self.state.lock().unwrap().log.clone()
    }

    fn refuse_puts_of(&self, bucket: u32, page: u32, status: u16) {
        self.state.lock().unwrap().refusals.insert((bucket, page), status);
    }

    fn stop_refusing(&self) {
        self.state.lock().unwrap().refusals.clear();
    }

    /// Another device (or an earlier install) puts these pages.
    fn put_by_another_device(&self, pages: Vec<EncryptedShard>) {
        let mut state = self.state.lock().unwrap();
        for shard in pages {
            state.next_version += 1;
            let version = state.next_version;
            state.shards.insert((shard.bucket, shard.page), (version, shard.blob));
        }
    }

    fn wipe(&self) {
        self.state.lock().unwrap().shards.clear();
    }

    fn pages(&self) -> BTreeSet<(u32, u32)> {
        self.state.lock().unwrap().shards.keys().copied().collect()
    }

    /// How many times each page was put.
    fn puts_per_page(&self) -> BTreeMap<(u32, u32), usize> {
        let mut count = BTreeMap::new();
        for request in self.requests().iter().filter(|r| r.method == "PUT") {
            *count.entry(request.page.unwrap()).or_default() += 1;
        }
        count
    }

    fn count(&self, method: &str) -> usize {
        self.requests().iter().filter(|r| r.method == method).count()
    }

    /// Requests per window of [`WINDOW`] since the clock started, up to and including the window `last`.
    fn per_window(&self, last: usize) -> Vec<usize> {
        let mut windows = vec![0; last + 1];
        for request in self.requests() {
            let window = (request.at.as_secs() / WINDOW.as_secs()) as usize;
            if window <= last {
                windows[window] += 1;
            }
        }
        windows
    }
}

impl SearchShardStore for ScriptedStore {
    fn master_key_bytes(&self) -> [u8; 32] {
        KEY
    }

    fn fetch_manifest<'a>(&'a self) -> StoreFuture<'a, Vec<SearchShardRef>> {
        Box::pin(async move {
            self.log("GET", None);
            let state = self.state.lock().unwrap();
            Ok(state
                .shards
                .iter()
                .map(|(&(bucket, page), (version, _))| SearchShardRef {
                    bucket,
                    page,
                    version: *version,
                })
                .collect())
        })
    }

    fn get_shard<'a>(&'a self, bucket: u32, page: u32) -> StoreFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move {
            self.log("GET", Some((bucket, page)));
            Ok(self
                .state
                .lock()
                .unwrap()
                .shards
                .get(&(bucket, page))
                .map(|(_, blob)| blob.clone()))
        })
    }

    fn put_shard<'a>(&'a self, shard: EncryptedShard) -> StoreFuture<'a, SearchShardRef> {
        Box::pin(async move {
            self.log("PUT", Some((shard.bucket, shard.page)));
            let mut state = self.state.lock().unwrap();
            if let Some(status) = state.refusals.get(&(shard.bucket, shard.page)).copied() {
                return Err(DesktopApiError::HttpStatus {
                    status: reqwest::StatusCode::from_u16(status).unwrap(),
                    snippet: "refused".into(),
                    retry_after_secs: None,
                }
                .into());
            }
            state.next_version += 1;
            let version = state.next_version;
            let (bucket, page) = (shard.bucket, shard.page);
            state.shards.insert((bucket, page), (version, shard.blob));
            Ok(SearchShardRef { bucket, page, version })
        })
    }

    fn delete_shard<'a>(&'a self, bucket: u32, page: u32) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            self.log("DELETE", Some((bucket, page)));
            self.state.lock().unwrap().shards.remove(&(bucket, page));
            Ok(())
        })
    }
}

/// A device: a state with a budget on the test's clock, the db it keeps its place in, and the local index.
struct Device {
    clock: Arc<ManualClock>,
    state: SearchSyncState,
}

impl Device {
    /// A device that pushes a small change on the next tick: most tests are not about the wait before it.
    fn new(clock: &Arc<ManualClock>, cap: usize) -> Self {
        let budget = RequestBudget::with_clock(cap, WINDOW, clock.clone());
        Self {
            clock: Arc::clone(clock),
            state: SearchSyncState::resumable_with_budget(budget).small_changes_at_once(),
        }
    }

    /// `ticks` ticks of `step` each: every tick the sync is asked once. Returns what the passes answered.
    fn run(
        &mut self,
        rt: &tokio::runtime::Runtime,
        db: &StateDb,
        index: &IncrementalLocalIndex,
        store: &ScriptedStore,
        ticks: usize,
        step: Duration,
    ) -> Vec<Result<SearchIndexSyncSummary, String>> {
        let mut passes = Vec::new();
        for _ in 0..ticks {
            self.clock.advance(step);
            if let Some(answer) = rt.block_on(self.state.sync_if_due(db, index, store)) {
                passes.push(answer.map_err(|e| format!("{e:#}")));
            }
        }
        passes
    }
}

pub(super) fn open_db() -> (tempfile::TempDir, StateDb) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = StateDb::open(dir.path().join("state.db")).expect("state db");
    (dir, db)
}

fn on_server(rt: &tokio::runtime::Runtime, store: &ScriptedStore) -> Option<SearchIndex> {
    rt.block_on(load_remote_index_from_store(&FixtureKey(store))).unwrap()
}

/// `load_remote_index_from_store` through the scripted store without its request log.
struct FixtureKey<'a>(&'a ScriptedStore);

impl SearchShardStore for FixtureKey<'_> {
    fn master_key_bytes(&self) -> [u8; 32] {
        KEY
    }
    fn fetch_manifest<'a>(&'a self) -> StoreFuture<'a, Vec<SearchShardRef>> {
        Box::pin(async move {
            Ok(self
                .0
                .state
                .lock()
                .unwrap()
                .shards
                .iter()
                .map(|(&(bucket, page), (version, _))| SearchShardRef {
                    bucket,
                    page,
                    version: *version,
                })
                .collect())
        })
    }
    fn get_shard<'a>(&'a self, bucket: u32, page: u32) -> StoreFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move {
            Ok(self
                .0
                .state
                .lock()
                .unwrap()
                .shards
                .get(&(bucket, page))
                .map(|(_, blob)| blob.clone()))
        })
    }
    fn put_shard<'a>(&'a self, _: EncryptedShard) -> StoreFuture<'a, SearchShardRef> {
        unreachable!("the reader never writes")
    }
    fn delete_shard<'a>(&'a self, _: u32, _: u32) -> StoreFuture<'a, ()> {
        unreachable!("the reader never deletes")
    }
}

/// A tenth of the production account against a tenth of the cap that, against the real cap, took the old push forever:
/// the first push needs four windows, and every window carries it further. Afterwards the device is idle.
#[test]
fn a_tenth_of_the_reference_account_converges_across_windows_and_then_makes_no_requests() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let names = reference_names(crate::test_api::large_account::LargeAccount::REFERENCE.files / 10);
    let index = index_of(&db, &names);
    let cap = 20;
    let mut device = Device::new(&clock, cap);

    // Six hours less a little, a tick every 30 s.
    let passes = device.run(&rt, &db, &index, &store, 700, Duration::from_secs(30));
    assert!(passes.len() >= 4, "the push goes on window after window: {passes:?}");

    let pages = store.pages();
    let per_window = store.per_window(35);
    eprintln!(
        "first push of {} files: {} pages, requests per window {:?}",
        names.len(),
        pages.len(),
        &per_window[..8]
    );
    // It converged: every file is on the server, every page was put once, and the first push took four windows.
    let restored = on_server(&rt, &store).expect("an index on the server");
    assert_eq!(restored.file_count(), names.len());
    assert!(
        store.puts_per_page().values().all(|puts| *puts == 1),
        "a page put once is not put again: {:?}",
        store
            .puts_per_page()
            .iter()
            .filter(|(_, n)| **n > 1)
            .collect::<Vec<_>>()
    );
    let busy: Vec<usize> = per_window.iter().take_while(|n| **n > 0).copied().collect();
    assert_eq!(
        busy.len(),
        pages.len().div_ceil(cap - 1),
        "windows with requests: {per_window:?}"
    );
    assert!(
        busy.iter().all(|n| *n <= cap),
        "the cap holds in every window: {busy:?}"
    );
    // And quiet: the windows after the push has finished make no request at all.
    assert!(
        per_window[busy.len()..].iter().all(|n| *n == 0),
        "an idle device makes no request: {per_window:?}"
    );
    // One cap announcement per window that met the cap, not one per refused request.
    assert_eq!(device.state.budget().notices() as usize, busy.len() - 1);
}

/// Six hours later the device asks the server once whether its pages are still there, and nothing else.
#[test]
fn a_settled_device_asks_the_server_once_in_six_hours() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let index = index_of(&db, &reference_names(300));
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    device.run(&rt, &db, &index, &store, 3, Duration::from_secs(2));
    let settled = store.requests().len();
    // Almost six hours of idle ticks.
    device.run(&rt, &db, &index, &store, 700, Duration::from_secs(30));
    assert_eq!(store.requests().len(), settled, "no request while idle");
    // Past the six hours: one request, the manifest.
    device.run(&rt, &db, &index, &store, 40, Duration::from_secs(30));
    let after: Vec<Request> = store.requests().split_off(settled);
    assert_eq!(after.len(), 1, "{after:?}");
    assert!(after[0].method == "GET" && after[0].page.is_none());
}

/// A server index that lost its pages is pushed again: the freshness check sees a page it put is gone.
#[test]
fn a_server_index_that_lost_its_pages_is_pushed_again() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let names = reference_names(300);
    let index = index_of(&db, &names);
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    device.run(&rt, &db, &index, &store, 3, Duration::from_secs(2));
    let pushed = store.pages();
    assert!(!pushed.is_empty());
    store.wipe();
    device.run(&rt, &db, &index, &store, 760, Duration::from_secs(30));
    assert_eq!(store.pages(), pushed, "every page is on the server again");
    assert_eq!(on_server(&rt, &store).unwrap().file_count(), names.len());
}

/// The full reference account (38,764 files) and the production sweep's account (about 340,000 rows) against the real
/// cap: pages are counted on the real index, the larger account's from the measured bytes per file.
#[test]
fn the_reference_account_needs_one_window_and_the_production_account_four() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let reference = crate::test_api::large_account::LargeAccount::REFERENCE.files;
    let index = index_of(&db, &reference_names(reference));
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    let passes = device.run(&rt, &db, &index, &store, 3, Duration::from_secs(30));
    let summary = passes
        .last()
        .expect("a pass")
        .as_ref()
        .expect("the reference account is pushed in one window");

    let pages = store.pages().len();
    let sizes: Vec<usize> = {
        let state = store.state.lock().unwrap();
        state.shards.values().map(|(_, blob)| blob.len()).collect()
    };
    let bytes: usize = sizes.iter().sum();
    let fullest = *sizes.iter().max().unwrap();
    // The production sweep read 341,379 file rows of one account (diag-prod-sweep.md, 2026-12-14).
    let sweep_files = 341_379usize;
    let per_bucket = (sweep_files * bytes / reference) as f64 / f64::from(DEFAULT_NUM_SHARDS);
    let sweep_pages = (f64::from(DEFAULT_NUM_SHARDS) * (per_bucket / fullest as f64).ceil()) as usize;
    let sweep_windows = sweep_pages.div_ceil(MAX_REQUESTS_PER_WINDOW - 1);
    eprintln!(
        "reference {reference} files: {pages} pages, {} requests in one window; production {sweep_files} rows: about {sweep_pages} pages, {} requests, {sweep_windows} windows",
        summary.requests,
        sweep_pages + sweep_windows
    );
    assert_eq!(
        summary.requests,
        pages + 1,
        "one manifest request and one request a page"
    );
    assert!(
        summary.requests <= MAX_REQUESTS_PER_WINDOW,
        "the reference account fits one window"
    );
    assert_eq!(summary.pages_left, 0);
    assert!(
        sweep_windows <= 4,
        "the production account: {sweep_pages} pages in {sweep_windows} windows"
    );
    // More pages than one window has requests: that is why a push has to go on from window to window. (The old push read
    // every page the server held before it put one, so on this account the reads alone used a window, every window.)
    assert!(sweep_pages > MAX_REQUESTS_PER_WINDOW);
}

/// The coordinates of the pages the local index makes (what a first push puts), without a server.
fn pages_of(names: &[(String, String)]) -> BTreeSet<(u32, u32)> {
    SearchIndex::build(names, DEFAULT_NUM_SHARDS)
        .encrypt_shards(&MasterKey::from_bytes(KEY))
        .unwrap()
        .iter()
        .map(|s| (s.bucket, s.page))
        .collect()
}

/// Buckets of several pages, a cap that cuts a bucket in the middle: the next window puts the pages that are left.
#[test]
fn a_cap_hit_in_the_middle_of_a_bucket_goes_on_without_putting_a_page_twice() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let names = wide_names(400);
    let index = index_of(&db, &names);
    let mut device = Device::new(&clock, 30);
    device.run(&rt, &db, &index, &store, 400, Duration::from_secs(30));
    let pages = store.pages();
    let multi_page_buckets = (0..DEFAULT_NUM_SHARDS)
        .filter(|b| pages.iter().filter(|(bucket, _)| bucket == b).count() > 1)
        .count();
    assert!(
        multi_page_buckets >= 30,
        "setup: buckets of several pages ({multi_page_buckets})"
    );
    assert!(
        store.puts_per_page().values().all(|puts| *puts == 1),
        "{:?}",
        store
            .puts_per_page()
            .iter()
            .filter(|(_, n)| **n > 1)
            .collect::<Vec<_>>()
    );
    assert_eq!(on_server(&rt, &store).unwrap().file_count(), names.len());
}

/// A change that is taken back after the push of its bucket was cut half way: the half-written bucket is written again.
/// (The numbers say the bucket is as it was when it was last pushed; the server holds some pages of the change.)
#[test]
fn a_change_taken_back_after_a_cut_push_leaves_no_half_written_bucket() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let original = wide_names(400);
    let mut index = index_of(&db, &original);
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));

    // The first file is renamed to another set of words; a device whose window has room for the manifest and one page
    // pushes the first bucket's first page and stops.
    let mut renamed = original.clone();
    renamed[0].1 = renamed[0].1.replace("t0x", "u0x");
    apply(&mut index, &db, records(&renamed));
    let mut cut = Device::new(&clock, 2);
    let passes = cut.run(&rt, &db, &index, &store, 1, Duration::from_secs(30));
    assert!(passes[0].as_ref().is_err_and(|e| e.contains("cap")), "{passes:?}");
    assert_eq!(
        store.count("PUT") - original_pages(&original),
        1,
        "one page of the change is on the server"
    );

    // The rename is taken back before the push goes on.
    apply(&mut index, &db, records(&original));
    let mut finish = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    finish.run(&rt, &db, &index, &store, 3, Duration::from_secs(30));

    // The bucket the cut push had started is put again, whole: its first page twice more (the first push, the cut, now).
    let puts: Vec<(u32, u32)> = store
        .requests()
        .iter()
        .filter(|r| r.method == "PUT")
        .filter_map(|r| r.page)
        .collect();
    let cut_page = puts[original_pages(&original)];
    assert_eq!(
        puts.iter().filter(|page| **page == cut_page).count(),
        3,
        "the half-written bucket {} was not written again",
        cut_page.0
    );
    assert_eq!(on_server(&rt, &store).unwrap().file_count(), original.len());
}

/// How many pages a first push of `names` puts.
fn original_pages(names: &[(String, String)]) -> usize {
    pages_of(names).len()
}

/// Fix-all 2 item 16: an app that was closed in the middle of the first push goes on from the pages put.
#[test]
fn a_restart_in_the_middle_of_a_push_resumes_where_it_stopped() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let names = reference_names(crate::test_api::large_account::LargeAccount::REFERENCE.files / 10);
    let first_index = index_of(&db, &names);
    let mut first = Device::new(&clock, 25);
    let passes = first.run(&rt, &db, &first_index, &store, 1, Duration::from_secs(2));
    assert!(passes[0].is_err(), "the first window ends at the cap");
    let before = store.pages().len();
    assert!(before > 0 && before < 64, "{before} pages put in the first window");
    drop(first);
    drop(first_index);

    // The app is started again: a new local index from the same rows, a new state with a full budget.
    let index = index_of(&db, &names);
    let mut second = Device::new(&clock, 25);
    second.run(&rt, &db, &index, &store, 400, Duration::from_secs(30));
    assert!(
        store.puts_per_page().values().all(|puts| *puts == 1),
        "a page put before the restart is not put after it"
    );
    assert_eq!(on_server(&rt, &store).unwrap().file_count(), names.len());
}

/// Fix-all 2 item 16: the server refuses one page (a 409 or 412). The other buckets are done and stay done; the
/// refused one is tried again alone, after a pause.
#[test]
fn a_409_on_one_shard_does_not_restart_the_others() {
    for status in [409u16, 412] {
        let rt = runtime();
        let clock = ManualClock::new();
        let (_dir, db) = open_db();
        let store = ScriptedStore::new(&clock);
        let names = reference_names(crate::test_api::large_account::LargeAccount::REFERENCE.files / 10);
        let index = index_of(&db, &names);
        let all = pages_of(&names);
        let refused = *all.iter().nth(all.len() / 2).unwrap();
        store.refuse_puts_of(refused.0, refused.1, status);
        let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);

        let first = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(1));
        assert!(first[0].as_ref().is_err_and(|e| e.contains("refused")), "{first:?}");
        let others: BTreeSet<(u32, u32)> = all.iter().copied().filter(|p| *p != refused).collect();
        assert_eq!(store.pages(), others, "every other bucket was pushed");

        // A pause later it tries the refused bucket again, alone: the manifest and that one page.
        let before_second = store.requests().len();
        let second = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(61));
        assert!(second.iter().all(Result::is_err), "{second:?}");
        let again: Vec<Request> = store.requests().split_off(before_second);
        let puts_again: Vec<(u32, u32)> = again
            .iter()
            .filter(|r| r.method == "PUT")
            .filter_map(|r| r.page)
            .collect();
        assert_eq!(
            puts_again,
            vec![refused],
            "{status}: only the refused page is tried again"
        );
        assert_eq!(again.len(), 2, "the manifest and the page: {again:?}");

        // Once the server takes it, everything is on the server, each page put once (the refused one aside).
        store.stop_refusing();
        device.run(&rt, &db, &index, &store, 10, Duration::from_secs(60));
        assert_eq!(store.pages(), all);
        let puts = store.puts_per_page();
        assert!(
            puts.iter().all(|(page, n)| *n == 1 || *page == refused),
            "{status}: {puts:?}"
        );
        assert_eq!(on_server(&rt, &store).unwrap().file_count(), names.len());
    }
}

/// What another device put in a bucket is read and kept when this device writes the bucket; its own pages are not
/// read back.
#[test]
fn a_page_another_device_wrote_is_merged_and_this_devices_own_are_not_read() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let names = reference_names(600);
    let index = index_of(&db, &names);
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));
    assert_eq!(
        store.count("GET"),
        1,
        "a first push on an empty server reads nothing but the manifest"
    );

    // The web app indexes a file this device has not heard of: its pages replace this device's in some buckets.
    let mut web = SearchIndex::new(DEFAULT_NUM_SHARDS);
    web.upsert("web-only-file", "web upload quarterly.pdf");
    let foreign = web.encrypt_shards(&MasterKey::from_bytes(KEY)).unwrap();
    let foreign_pages = foreign.len();
    store.put_by_another_device(foreign);

    // Every name changes here: every bucket is written again.
    let renamed: Vec<(String, String)> = names.iter().map(|(i, n)| (i.clone(), format!("{n} v2"))).collect();
    let mut changed = records(&renamed);
    changed.values_mut().for_each(|r| r.rel_path = r.name.clone());
    let mut index = index;
    assert_eq!(apply(&mut index, &db, changed), names.len());
    let gets_before = store.count("GET");
    let passes = device.run(&rt, &db, &index, &store, 3, Duration::from_secs(61));
    assert!(passes.iter().any(Result::is_ok), "{passes:?}");

    // Only the pages another device wrote were read (and the manifest), and what it indexed is still there.
    let reads = store.count("GET") - gets_before;
    assert_eq!(reads, foreign_pages + 1, "the foreign pages and the manifest");
    let restored = on_server(&rt, &store).unwrap();
    assert_eq!(restored.file_count(), names.len() + 1);
    assert_eq!(
        restored.query("quarterly"),
        BTreeSet::from(["web-only-file".to_string()])
    );
    assert_eq!(restored.query("v2").len(), names.len());
}

/// A page nobody can read is replaced, not merged.
#[test]
fn a_page_that_cannot_be_read_is_replaced_and_one_beyond_the_new_pages_removed() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let names = reference_names(200);
    let index = index_of(&db, &names);
    let probe = pages_of(&names);
    let bucket = probe.iter().next().unwrap().0;
    store.put_by_another_device(vec![
        EncryptedShard {
            bucket,
            page: 0,
            blob: vec![1, 2, 3],
        },
        EncryptedShard {
            bucket,
            page: 5,
            blob: vec![4, 5, 6],
        },
    ]);
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    let passes = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));
    assert!(passes[0].is_ok(), "{passes:?}");
    assert_eq!(
        store.pages(),
        probe,
        "the unreadable pages are gone, the index is the local one"
    );
    assert_eq!(on_server(&rt, &store).unwrap().file_count(), names.len());
}

/// A bulk change (an import, a first sync) is pushed once it has been still for a while, not on every tick; a rename
/// goes at once.
#[test]
fn a_bulk_change_waits_for_the_index_to_be_still_and_a_rename_does_not() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let mut index = index_of(&db, &reference_names(50));
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));

    // A rename: pushed on the next tick.
    let mut names = reference_names(50);
    names[3].1 = "renamed once.txt".into();
    apply(&mut index, &db, records(&names));
    let passes = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));
    assert_eq!(passes.len(), 1, "a rename is not held back");
    let sent = store.requests().len();

    // An import of 600 files arriving over a minute, a hundred every ten seconds: nothing is pushed while it goes on.
    let all = reference_names(650);
    let mut growing = names.clone();
    for chunk in 0..6usize {
        growing.extend(all.iter().skip(50 + chunk * 100).take(100).cloned());
        apply(&mut index, &db, records(&growing));
        let passes = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(10));
        assert!(passes.is_empty(), "held back while the import goes on (chunk {chunk})");
    }
    assert_eq!(store.requests().len(), sent, "no request while it is going on");
    // Twenty seconds after the last change it is pushed, all of it, once.
    let passes = device.run(&rt, &db, &index, &store, 4, Duration::from_secs(10));
    assert_eq!(passes.len(), 1, "{passes:?}");
    assert!(passes[0].is_ok());
    assert_eq!(on_server(&rt, &store).unwrap().file_count(), 650);
}

/// Files that change one by one are one push, two minutes after the last of them: a push reads all names.
#[test]
fn ten_small_changes_are_one_push() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    // Ten files that all fall in the same few buckets, before and after their rename: together still a small change.
    let buckets = SearchIndex::new(DEFAULT_NUM_SHARDS);
    let few = BULK_DIRTY_BUCKETS as u32 - 1;
    let files: Vec<(String, String, String)> = (0..100_000u32)
        .map(|i| {
            (
                format!("b0000006-0025-4000-8000-{i:012x}"),
                format!("before{i:06}"),
                format!("after{i:06}"),
            )
        })
        .filter(|(id, before, after)| {
            buckets.shard_for_file(id) < few
                && buckets.shard_for_token(before) < few
                && buckets.shard_for_token(after) < few
        })
        .take(10)
        .collect();
    assert_eq!(files.len(), 10);
    let mut names: Vec<(String, String)> = files
        .iter()
        .map(|(id, before, _)| (id.clone(), before.clone()))
        .collect();
    let mut index = index_of(&db, &names);
    let mut device = Device {
        clock: Arc::clone(&clock),
        state: SearchSyncState::resumable_with_budget(RequestBudget::with_clock(
            MAX_REQUESTS_PER_WINDOW,
            WINDOW,
            clock.clone(),
        )),
    };
    // What a start finds does not wait.
    let passes = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));
    assert_eq!(passes.len(), 1, "{passes:?}");
    let sent = store.requests().len();

    // A name that changes and changes back owes nothing, and an hour later it takes nothing from the wait.
    let before = names[0].1.clone();
    for name in [files[0].2.clone(), before] {
        names[0].1 = name;
        apply(&mut index, &db, records(&names));
        let passes = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(10));
        assert!(passes.is_empty(), "{passes:?}");
    }
    let passes = device.run(&rt, &db, &index, &store, 60, Duration::from_secs(60));
    assert!(passes.is_empty(), "{passes:?}");

    for (i, (_, _, after)) in files.iter().enumerate() {
        names[i].1 = after.clone();
        apply(&mut index, &db, records(&names));
        let passes = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(10));
        assert!(passes.is_empty(), "held back while files change (rename {i})");
    }
    let passes = device.run(&rt, &db, &index, &store, 11, Duration::from_secs(10));
    assert!(passes.is_empty(), "not still for two minutes yet: {passes:?}");
    assert_eq!(store.requests().len(), sent, "no request until then");

    // Two minutes after the last one all ten go in one push, and nothing is left for the ticks that follow.
    let passes = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(10));
    assert_eq!(passes.len(), 1);
    assert!(passes[0].is_ok(), "{passes:?}");
    let passes = device.run(&rt, &db, &index, &store, 30, Duration::from_secs(10));
    assert!(passes.is_empty(), "{passes:?}");
    let restored = on_server(&rt, &store).unwrap();
    assert_eq!(restored.file_count(), 10);
    for (id, before, after) in &files {
        assert_eq!(restored.query(after), BTreeSet::from([id.clone()]));
        assert!(restored.query(before).is_empty());
    }
}

/// A change that never stops does not hold the push back for ever.
#[test]
fn a_change_that_never_stops_holds_the_push_back_for_ten_minutes_at_most() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let mut names = reference_names(600);
    let mut index = index_of(&db, &names);
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));
    let mut passes = Vec::new();
    for round in 0..80usize {
        // Every ten seconds a tenth of the names change.
        for (i, (_, name)) in names.iter_mut().enumerate().filter(|(i, _)| i % 10 == round % 10) {
            *name = format!("{name} {round}-{i}");
        }
        apply(&mut index, &db, records(&names));
        passes.extend(device.run(&rt, &db, &index, &store, 1, Duration::from_secs(10)));
        if !passes.is_empty() {
            break;
        }
    }
    let at = clock.elapsed();
    assert_eq!(passes.len(), 1);
    assert!(
        at >= Duration::from_secs(10 * 60) && at <= Duration::from_secs(10 * 60 + 40),
        "pushed after {at:?}"
    );
}

/// The cap is announced once per window, however many requests it refuses.
#[test]
fn the_cap_is_announced_once_per_window() {
    let clock = ManualClock::new();
    let budget = RequestBudget::with_clock(5, WINDOW, clock.clone());
    for _ in 0..40 {
        let _ = budget.take();
    }
    assert_eq!(budget.notices(), 1);
    clock.advance(Duration::from_secs(300));
    for _ in 0..40 {
        let _ = budget.take();
    }
    assert_eq!(budget.notices(), 1, "the window has not slid");
    clock.advance(WINDOW);
    for _ in 0..40 {
        let _ = budget.take();
    }
    assert_eq!(budget.notices(), 2);
}

/// The time a pass that met the cap waits is the time the window needs to slide, not a failure's backoff.
#[test]
fn a_pass_that_met_the_cap_goes_on_when_the_window_has_slid_not_before() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let index = index_of(
        &db,
        &reference_names(crate::test_api::large_account::LargeAccount::REFERENCE.files / 10),
    );
    let mut device = Device::new(&clock, 20);
    let first = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(1));
    assert!(first[0].as_ref().is_err_and(|e| e.contains("cap")));
    let before = store.requests().len();
    // Nine and a half minutes later: still the same window.
    let none = device.run(&rt, &db, &index, &store, 19, Duration::from_secs(30));
    assert!(none.is_empty());
    assert_eq!(store.requests().len(), before);
    // The window has slid: the push goes on, and a failure's backoff was never applied (it would be 60 s, then 120 s).
    let next = device.run(&rt, &db, &index, &store, 2, Duration::from_secs(30));
    assert_eq!(next.len(), 1);
    assert!(store.requests().len() > before);
}

/// A kept progress that does not read is no progress: the push starts as a first start does.
#[test]
fn a_kept_progress_that_does_not_read_is_ignored() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    db.put_search_push_progress("{ this is not progress").unwrap();
    let store = ScriptedStore::new(&clock);
    let names = reference_names(120);
    let index = index_of(&db, &names);
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    let passes = device.run(&rt, &db, &index, &store, 2, Duration::from_secs(2));
    assert!(passes.iter().any(Result::is_ok), "{passes:?}");
    assert_eq!(on_server(&rt, &store).unwrap().file_count(), names.len());
    let kept = db.search_push_progress().unwrap().unwrap();
    assert!(
        kept.starts_with('{') && kept.contains("\"buckets\""),
        "the new progress replaced it"
    );
    assert!(
        !kept.contains("report"),
        "no name in what is kept: {}",
        &kept[..kept.len().min(200)]
    );
}

/// The numbers `IncrementalLocalIndex` keeps through changes are the numbers of a scan of the same index.
#[test]
fn the_numbers_kept_through_changes_are_the_numbers_of_a_scan() {
    let (_dir, db) = open_db();
    let mut names = reference_names(300);
    let mut index = index_of(&db, &names);
    // Renames, a removal and an addition, in three steps.
    names[10].1 = "renamed ten.txt".into();
    names[250].1 = "Überweisung 2026.pdf".into();
    apply(&mut index, &db, records(&names));
    names.remove(40);
    names.push(("added-0001".into(), "A new file.docx".into()));
    apply(&mut index, &db, records(&names));
    let local = build_local_index(&db).unwrap();
    assert_eq!(local.records.len(), names.len());
    let numbers = names::digests(&db).unwrap();
    assert_eq!(numbers, BucketDigests::scan(&local));
    let (_dir, db) = open_db();
    let fresh = index_of(&db, &names);
    assert_eq!(&numbers, fresh.digests());
}

/// Names core's rules make something of: accents, camel case, words twice, a final sigma, no word at all, an old name.
fn odd_names() -> Vec<(String, String)> {
    [
        "myVacationPhoto IMG_2024.JPG",
        "Café_Münchën.txt",
        "song song.SONG",
        "ΟΔΟΣ.ΟΔΟΣ",
        "su\u{FB00}ix ①.txt",
        "...",
        "İstanbul Straße.pdf",
        " leading and trailing .md ",
        "日本語 ファイル.txt",
        "2024.2024.report",
    ]
    .iter()
    .enumerate()
    .map(|(i, name)| (format!("0dd00000-0025-4000-8000-{i:012x}"), (*name).to_string()))
    .collect()
}

/// What is inside each page: the seal has a random nonce, so two seals of the same page differ and what they hold does
/// not.
fn opened<'a>(pages: impl IntoIterator<Item = (u32, u32, &'a [u8])>) -> BTreeMap<(u32, u32), Vec<u8>> {
    let master = MasterKey::from_bytes(KEY);
    pages
        .into_iter()
        .map(|(bucket, page, blob)| {
            let key = derive_search_index_key(&master, bucket);
            (
                (bucket, page),
                decrypt_chunk_raw(&key, blob).expect("a page this key opens"),
            )
        })
        .collect()
}

fn opened_on(store: &ScriptedStore) -> BTreeMap<(u32, u32), Vec<u8>> {
    let state = store.state.lock().unwrap();
    opened(state.shards.iter().map(|((b, p), (_, blob))| (*b, *p, blob.as_slice())))
}

fn opened_from(index: &SearchIndex) -> BTreeMap<(u32, u32), Vec<u8>> {
    let pages = index.encrypt_shards(&MasterKey::from_bytes(KEY)).unwrap();
    opened(pages.iter().map(|s| (s.bucket, s.page, s.blob.as_slice())))
}

/// Not `assert_eq`: a page is names, and a failure would print megabytes of them.
fn assert_same_pages(got: &BTreeMap<(u32, u32), Vec<u8>>, want: &BTreeMap<(u32, u32), Vec<u8>>, what: &str) {
    let differ: Vec<&(u32, u32)> = got
        .keys()
        .chain(want.keys())
        .filter(|at| got.get(*at) != want.get(*at))
        .collect();
    assert!(!want.is_empty(), "{what}: no page to compare");
    assert!(
        differ.is_empty(),
        "{what}: pages that differ: {differ:?} of {}",
        want.len()
    );
}

/// drive-mac-093-10: the pages made one bucket at a time from `state.db` are, byte for byte, the ones core makes of the
/// whole index in memory (the code before), on a first push and after renames, removals and additions.
#[test]
fn the_pages_are_the_ones_of_an_index_in_memory_byte_for_byte() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let mut names = reference_names(4_000);
    names.extend(wide_names(400));
    names.extend(odd_names());
    let mut index = index_of(&db, &names);
    let mut device = Device::new(&clock, 100_000);
    let first = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));
    assert!(first[0].is_ok(), "{first:?}");
    let old = build_local_index(&db).unwrap().index;
    let pages = opened_from(&old);
    assert!(pages.len() > 64, "setup: buckets of several pages ({})", pages.len());
    assert_same_pages(&opened_on(&store), &pages, "first push");

    for (i, (_, name)) in names.iter_mut().enumerate().filter(|(i, _)| i % 97 == 0) {
        *name = format!("Renamed myFile {i}.txt");
    }
    names.drain(200..230);
    names.push(("added-0001".into(), "Annual report added.pdf".into()));
    apply(&mut index, &db, records(&names));
    // A bulk change is held until the index has been still: the first tick sees it, the next one pushes it.
    let second = device.run(&rt, &db, &index, &store, 2, Duration::from_secs(60));
    assert!(second.last().is_some_and(|pass| pass.is_ok()), "{second:?}");
    let old = build_local_index(&db).unwrap().index;
    assert_same_pages(&opened_on(&store), &opened_from(&old), "after changes");
}

/// The merge with what another device indexed is the old merge byte for byte: the other device's files stay, a file it
/// has under an old name loses the old words (their buckets are not the bucket of the file's record), a file known to
/// be gone goes out.
#[test]
fn a_merge_is_the_merge_of_an_index_in_memory_byte_for_byte() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let names = reference_names(3_000);
    let index = index_of(&db, &names);

    let mut theirs: Vec<(String, String)> = names.iter().step_by(2).cloned().collect();
    for (i, (_, name)) in theirs.iter_mut().enumerate().filter(|(i, _)| i % 11 == 0) {
        *name = format!("older{} wording{}.txt", i, i % 7);
    }
    for i in 0..40 {
        theirs.push((format!("web-only-{i}"), format!("web upload quarterly {i}.pdf")));
        theirs.push((format!("gone-{i}"), format!("Annual report deleted{i}.pdf")));
        db.put_owned_key_record(&crate::owner_keys::OwnedKeyRecord {
            file_id: format!("gone-{i}"),
            ..Default::default()
        })
        .unwrap();
    }
    let theirs = SearchIndex::build(&theirs, DEFAULT_NUM_SHARDS);
    let master = MasterKey::from_bytes(KEY);
    let foreign = theirs.encrypt_shards(&master).unwrap();

    let mut old = SearchIndex::from_encrypted_shards(&master, &foreign, DEFAULT_NUM_SHARDS).unwrap();
    for (id, record) in &build_local_index(&db).unwrap().records {
        old.upsert(id, &record.name);
    }
    for i in 0..40 {
        old.remove(&format!("gone-{i}"));
    }

    store.put_by_another_device(foreign);
    let mut device = Device::new(&clock, 100_000);
    let pass = device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));
    assert!(pass[0].as_ref().is_ok_and(|s| s.get_count > 0), "{pass:?}");
    assert_same_pages(&opened_on(&store), &opened_from(&old), "merge");
    let restored = on_server(&rt, &store).unwrap();
    assert!(restored.query("older0").is_empty() && restored.query("deleted3").is_empty());
    assert_eq!(restored.query("quarterly").len(), 40);
}

/// A server that has the account's data taken off this computer as soon as a pass has asked for the manifest.
struct SignsOut<'a>(&'a ScriptedStore, &'a StateDb);

impl SearchShardStore for SignsOut<'_> {
    fn master_key_bytes(&self) -> [u8; 32] {
        KEY
    }
    fn fetch_manifest<'a>(&'a self) -> StoreFuture<'a, Vec<SearchShardRef>> {
        Box::pin(async move {
            let manifest = self.0.fetch_manifest().await;
            self.1.clear_account_data(false).unwrap();
            manifest
        })
    }
    fn get_shard<'a>(&'a self, bucket: u32, page: u32) -> StoreFuture<'a, Option<Vec<u8>>> {
        self.0.get_shard(bucket, page)
    }
    fn put_shard<'a>(&'a self, shard: EncryptedShard) -> StoreFuture<'a, SearchShardRef> {
        self.0.put_shard(shard)
    }
    fn delete_shard<'a>(&'a self, bucket: u32, page: u32) -> StoreFuture<'a, ()> {
        self.0.delete_shard(bucket, page)
    }
}

/// The names are read while the push runs: a sign-out that empties them in the middle writes nothing and, above all,
/// removes no page of the account's index from the server.
#[test]
fn a_sign_out_in_the_middle_of_a_push_takes_nothing_off_the_server() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let mut names = reference_names(600);
    let mut index = index_of(&db, &names);
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));
    let before = opened_on(&store);
    let puts = store.count("PUT");

    names.iter_mut().for_each(|(_, name)| name.push_str(".bak"));
    apply(&mut index, &db, records(&names));
    // A bulk change is held until the index has been still: the first tick sees it, the next one pushes it.
    assert!(
        device
            .run(&rt, &db, &index, &store, 1, Duration::from_secs(60))
            .is_empty(),
        "setup: held"
    );
    clock.advance(Duration::from_secs(60));
    let pass = rt.block_on(device.state.sync_if_due(&db, &index, &SignsOut(&store, &db)));
    assert!(pass.is_some(), "setup: a pass was due");
    assert!(
        db.list_files().unwrap().is_empty(),
        "setup: the sign-out came during the pass"
    );
    assert_eq!(store.count("DELETE"), 0);
    assert_eq!(store.count("PUT"), puts);
    assert_same_pages(&opened_on(&store), &before, "after the sign-out");
}

/// The same, with a file deleted just before: the number of its buckets is not known when the pass begins, so what tells
/// an empty bucket from an emptied index is that the index is whole and the account's.
#[test]
fn a_sign_out_in_the_middle_of_a_push_after_a_delete_takes_nothing_off_the_server() {
    let rt = runtime();
    let clock = ManualClock::new();
    let (_dir, db) = open_db();
    let store = ScriptedStore::new(&clock);
    let mut names = reference_names(600);
    let mut index = index_of(&db, &names);
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));
    let before = opened_on(&store);
    let puts = store.count("PUT");

    names.remove(7);
    apply(&mut index, &db, records(&names));
    assert!(!index.digests().all_known(), "setup: a number went with the file");
    clock.advance(Duration::from_secs(60));
    let pass = rt.block_on(device.state.sync_if_due(&db, &index, &SignsOut(&store, &db)));
    assert!(pass.is_some(), "setup: a pass was due");
    assert_eq!((store.count("DELETE"), store.count("PUT")), (0, puts));
    assert_same_pages(&opened_on(&store), &before, "after the sign-out");

    // And without a sign-out the file goes from the server.
    let (_dir, db) = open_db();
    let mut index = index_of(&db, &names);
    names.remove(7);
    let gone = reference_names(600)[8].0.clone();
    apply(&mut index, &db, records(&names));
    let mut device = Device::new(&clock, MAX_REQUESTS_PER_WINDOW);
    let store = ScriptedStore::new(&clock);
    device.run(&rt, &db, &index, &store, 1, Duration::from_secs(2));
    let old = build_local_index(&db).unwrap();
    assert!(!old.records.contains_key(&gone), "setup");
    assert_same_pages(&opened_on(&store), &opened_from(&old.index), "after a delete");
}
