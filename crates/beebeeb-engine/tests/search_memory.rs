//! drive-mac-093-10: what the search index costs in memory on a library of 341,000 files (measured on a Mac: 5.57 million
//! small allocations that stayed when the app was idle).
//!
//! A counting allocator (this test binary only) says how many allocations and bytes are live after a refresh, how high
//! they went during a second refresh, a refresh after a change and one quick search. SQLite allocates outside Rust, so
//! its own memory is read apart. One test, so nothing else allocates beside it.
//!
//! The speed bound is for a release build: the suite's debug build prints the time, and `BB_SEARCH_SPEED=1` (set it on
//! an optimised build) checks it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use beebeeb_core::search_index::EncryptedShard;
use beebeeb_engine::api_client::SearchShardRef;
use beebeeb_engine::desktop_search::{
    IncrementalLocalIndex, REQUEST_WINDOW, RequestBudget, SearchShardStore, SearchSyncState,
};
use beebeeb_engine::drive_v2::{model, model_shell};
use beebeeb_engine::state_db::StateDb;

struct Counting;

static LIVE_BYTES: AtomicIsize = AtomicIsize::new(0);
static LIVE_ALLOCATIONS: AtomicIsize = AtomicIsize::new(0);
static PEAK_BYTES: AtomicIsize = AtomicIsize::new(0);

fn grew(by: isize) {
    let now = LIVE_BYTES.fetch_add(by, Ordering::Relaxed) + by;
    PEAK_BYTES.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: every call goes to the system allocator unchanged; only counters are kept beside it.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let at = unsafe { System.alloc(layout) };
        if !at.is_null() {
            LIVE_ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            grew(layout.size() as isize);
        }
        at
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        unsafe { System.dealloc(at, layout) };
        LIVE_ALLOCATIONS.fetch_sub(1, Ordering::Relaxed);
        LIVE_BYTES.fetch_sub(layout.size() as isize, Ordering::Relaxed);
    }
    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let new = unsafe { System.realloc(at, layout, size) };
        if !new.is_null() {
            grew(size as isize - layout.size() as isize);
        }
        new
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

const FILES: usize = 341_000;
const MB: f64 = 1024.0 * 1024.0;

/// What one step cost, against where it began.
#[derive(Debug, Clone, Copy)]
struct Cost {
    live_bytes: isize,
    live_allocations: isize,
    peak_bytes: isize,
    took: Duration,
}

fn measured<T>(what: &str, step: impl FnOnce() -> T) -> (T, Cost) {
    let (bytes, allocations) = (
        LIVE_BYTES.load(Ordering::Relaxed),
        LIVE_ALLOCATIONS.load(Ordering::Relaxed),
    );
    PEAK_BYTES.store(bytes, Ordering::Relaxed);
    let started = Instant::now();
    let out = step();
    let cost = Cost {
        took: started.elapsed(),
        live_bytes: LIVE_BYTES.load(Ordering::Relaxed) - bytes,
        live_allocations: LIVE_ALLOCATIONS.load(Ordering::Relaxed) - allocations,
        peak_bytes: PEAK_BYTES.load(Ordering::Relaxed) - bytes,
    };
    // SAFETY: reads a counter of the linked SQLite.
    let sqlite = unsafe { rusqlite::ffi::sqlite3_memory_used() };
    println!(
        "search memory, {what}: live {:.1} MB in {} allocations ({:.2} per file), peak {:.1} MB, SQLite {:.1} MB, {:?}",
        cost.live_bytes as f64 / MB,
        cost.live_allocations,
        cost.live_allocations as f64 / FILES as f64,
        cost.peak_bytes as f64 / MB,
        sqlite as f64 / MB,
        cost.took,
    );
    (out, cost)
}

/// The name of file `i`: camera pictures, documents of a few words and code, as a real library mixes them.
fn name(i: usize) -> String {
    const WORDS: [&str; 16] = [
        "Annual report",
        "Café receipts",
        "Überweisung",
        "invoice",
        "budget",
        "meeting notes",
        "contract",
        "scan",
        "holiday",
        "myProjectPlan",
        "index",
        "README",
        "Screenshot",
        "final",
        "draft",
        "export",
    ];
    const EXT: [&str; 8] = ["pdf", "docx", "txt", "xlsx", "jpg", "ts", "json", "png"];
    match i % 10 {
        0..=4 => format!("IMG_{:06}.{}", i, if i.is_multiple_of(3) { "HEIC" } else { "jpg" }),
        5..=8 => format!("{} {} {i:06}.{}", WORDS[i / 10 % 16], WORDS[i / 7 % 16], EXT[i / 3 % 8]),
        _ => format!("{}.{}", WORDS[i / 10 % 16], EXT[i / 3 % 8]),
    }
}

fn seed(path: &std::path::Path) {
    let mut conn = rusqlite::Connection::open(path).unwrap();
    let tx = conn.transaction().unwrap();
    {
        let mut insert = tx
            .prepare(
                "INSERT INTO files (file_id, path, status, size_bytes, modified_at, remote_updated_at, item_kind)
                 VALUES (?1, ?2, 'cloud_only', 1234, 1775000000, 1775000000, 'file')",
            )
            .unwrap();
        for i in 0..FILES {
            // Ids in no order, as the server's are.
            let mixed = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let id = format!("{:08x}-0025-4000-8000-{i:012x}", mixed >> 32);
            let path = format!("Library/Year {}/Folder {:04}/{}", 2000 + i % 26, i % 4000, name(i));
            insert.execute(rusqlite::params![id, path]).unwrap();
        }
    }
    tx.commit().unwrap();
}

/// A server that keeps nothing: what a push holds is its own.
struct Nowhere;

type Answer<'a, T> = Pin<Box<dyn Future<Output = anyhow::Result<T>> + Send + 'a>>;

impl SearchShardStore for Nowhere {
    fn master_key_bytes(&self) -> [u8; 32] {
        [7; 32]
    }
    fn fetch_manifest<'a>(&'a self) -> Answer<'a, Vec<SearchShardRef>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn get_shard<'a>(&'a self, _: u32, _: u32) -> Answer<'a, Option<Vec<u8>>> {
        Box::pin(async { Ok(None) })
    }
    fn put_shard<'a>(&'a self, shard: EncryptedShard) -> Answer<'a, SearchShardRef> {
        Box::pin(async move {
            Ok(SearchShardRef {
                bucket: shard.bucket,
                page: shard.page,
                version: 1,
            })
        })
    }
    fn delete_shard<'a>(&'a self, _: u32, _: u32) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn the_search_index_of_a_large_library_does_not_live_in_memory() {
    static ONCE: AtomicBool = AtomicBool::new(false);
    assert!(!ONCE.swap(true, Ordering::Relaxed), "one measurement a process");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    seed(&path);

    let mut index = IncrementalLocalIndex::new();
    let (changed, first) = measured("first refresh", || index.refresh(&db).unwrap());
    assert_eq!(changed, FILES);
    let (changed, second) = measured("second refresh", || index.refresh(&db).unwrap());
    assert_eq!(changed, 0);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE files SET path = path || '.bak' WHERE path LIKE '%/IMG_00001%'",
            [],
        )
        .unwrap();
    let (_, renamed) = measured("refresh after a rename", || index.refresh(&db).unwrap());

    let mut searches = Vec::new();
    for (query, some) in [
        ("img", true),
        ("annual report 000", true),
        ("e", true),
        ("mage_nothing", false),
        ("340995", true),
        ("index.ts", true),
        ("0", true),
        ("report", true),
    ] {
        // Five, and the fastest counts for the time: the machine that runs this builds other things meanwhile.
        for run in 1..=5 {
            let (found, cost) = measured(&format!("quick search {query:?}, {run} of 5"), || {
                model_shell::search(&db, query).unwrap()
            });
            assert_eq!(!found.is_empty(), some, "{query}: {} results", found.len());
            searches.push((query, cost));
        }
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let no_cap = RequestBudget::new(usize::MAX, REQUEST_WINDOW);
    let (summary, pushed) = measured("first push", || {
        runtime
            .block_on(SearchSyncState::with_budget(no_cap).sync_if_due(&db, &index, &Nowhere))
            .expect("a push is due")
            .unwrap()
    });
    assert!(summary.put_count >= 64, "{summary:?}");

    // For comparison, not the index's: what a read of every row costs its caller.
    measured("every row, list_files", || db.list_files().unwrap().len());
    measured("every row, file_overview_rows", || {
        db.file_overview_rows().unwrap().len()
    });
    measured("every row, list_tree_rows", || db.list_tree_rows().unwrap().len());
    measured("every row, available_offline_count", || {
        model::available_offline_count(&db)
    });
    measured("every row, storage_split", || model::storage_split(&db).unwrap());

    let within = |what: &str, bytes: isize, most: f64| {
        let mb = bytes as f64 / MB;
        assert!(mb < most, "{what}: {mb:.1} MB, at most {most} MB");
    };
    within(
        "live after a refresh",
        first.live_bytes + second.live_bytes + renamed.live_bytes,
        40.0,
    );
    within("peak of the first refresh", first.peak_bytes, 120.0);
    within("peak of a second refresh", first.live_bytes + second.peak_bytes, 120.0);
    within(
        "peak of a refresh after a rename",
        first.live_bytes + renamed.peak_bytes,
        120.0,
    );
    within("peak of a first push", first.live_bytes + pushed.peak_bytes, 130.0);
    for (query, cost) in &searches {
        within(&format!("peak of the quick search {query:?}"), cost.peak_bytes, 120.0);
    }
    if std::env::var_os("BB_SEARCH_SPEED").is_some() {
        for five in searches.chunks(5) {
            let took = five.iter().map(|(_, cost)| cost.took).min().unwrap();
            assert!(
                took < Duration::from_millis(100),
                "quick search {:?}: {took:?}",
                five[0].0
            );
        }
    }
}
