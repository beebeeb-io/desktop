//! The Photos grid's first screen on a large account, against the sync engine's writes (fix-all C1, the proof of mac-272).
//!
//! A local state of 300,000 rows (40,000 photos) in WAL mode; a second connection writes 200 rows a second the whole
//! time (the sync engine); a loopback server answers every thumbnail GET in 50 ms; the real `EngineThumbStore` is drawn
//! with a first screen of 60 tiles, then with 9 more screens (600 pictures: what the store holds at once). One library read (two full scans of the rows, on the one
//! kept read connection the tiles read through) runs while the first screen loads, as after a sync check.
//!
//! Held:
//! * read-write opens of the state database during the run (`StateDb::read_write_opens`): 0. A thumbnail only reads;
//!   an open for changes is the journal mode, `BEGIN IMMEDIATE` and the schema migration behind the writer, per tile;
//! * never more than 6 thumbnail requests at the server at once;
//! * the first screen of 60 tiles complete within 2 s (floor: 60 / 6 workers x 50 ms = 0.5 s). An optimised build's
//!   budget, as `large_account_budget.rs`: an unoptimised build prints the number and does not hold it.
//!
//! Run: cargo test --locked --release --config profile.release.debug-assertions=true --test photos_first_screen_budget -- --nocapture
//! Add `-- --exact the_first_screen_of_photos_draws_while_the_sync_engine_writes`: as in `large_account_budget.rs`, the included
//! modules carry the app's whole unit suite into this binary, and CI runs only this test here.
//! BB_BUDGET_SCALE (a number, default 1) raises the time budget on a slow machine; the counts are never scaled.
#![allow(warnings)]

// Every module of `src/main.rs`, at this crate's root (the app's `pub(in crate::engine_host::…)` paths need them
// there). `engine_host` and `log_file` are `<name>/mod.rs`: a `#[path]` file reads its children from its own folder.
#[path = "../src/engine_host/mod.rs"]
mod engine_host;
#[cfg(feature = "feedback")]
#[path = "../src/feedback/mod.rs"]
mod feedback;
#[path = "../src/frames/mod.rs"]
mod frames;
#[path = "../src/log_file/mod.rs"]
mod log_file;
#[path = "../src/media/mod.rs"]
mod media;
#[path = "../src/shell/mod.rs"]
mod shell;
#[path = "../src/source.rs"]
mod source;
#[path = "../src/source_engine.rs"]
mod source_engine;
#[path = "../src/text_kit/mod.rs"]
mod text_kit;
#[path = "../src/theme/mod.rs"]
mod theme;
#[path = "../src/ui/mod.rs"]
mod ui;
#[path = "../src/windows_floor.rs"]
mod windows_floor;
#[path = "../src/office_log.rs"]
mod office_log;
pub use shell::registry::view;
pub use shell::state::{State, init, load};
pub use shell::{FAMILIES, FONTS, TITLEBAR_H};


use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use beebeeb_engine::account_binding::Identity;
use beebeeb_engine::app::photos_api::ThumbCut;
use beebeeb_engine::app::{Engine, EngineConfig};
use beebeeb_engine::host::ChannelHost;
use beebeeb_engine::identity::TEST;
use beebeeb_engine::signin::memory_store::MemoryCredentials;
use beebeeb_engine::state_db::{FileStatus, ItemKind, StateDb};
use beebeeb_engine::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use beebeeb_engine::test_api::{FakeApi, Handler, Reply, Request};
use zeroize::Zeroizing;

use engine_host::thumbs::EngineThumbStore;

const EMAIL: &str = "photos-first-screen@example.invalid";
const PASSWORD: &str = "an invented password for the bench";

const ROWS: usize = 300_000;
const PHOTOS: usize = 40_000;
const SCREEN: usize = 60;
/// After the first screen. 10 screens in all: 600 pictures, what the store holds at once (`thumbs::MAX_PICTURES`); an
/// 11th would wait for a picture to leave, which a test build's 20 s `WISH_LIVES` makes a wait of its own.
const MORE_SCREENS: usize = 9;
const SERVER_MS: u64 = 50;
const WRITES_A_SECOND: u64 = 200;
const WORKERS: usize = 6;
const FIRST_SCREEN_BUDGET_MS: f64 = 2_000.0;

/// A small invented picture, as a PNG.
fn picture() -> Vec<u8> {
    let (w, h) = (64u32, 64u32);
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("a header");
        let pixels: Vec<u8> = (0..w * h).flat_map(|i| [(i % 251) as u8, (i / 64) as u8, 90, 255]).collect();
        writer.write_image_data(&pixels).expect("the pixels");
    }
    out
}

fn photo_id(n: usize) -> String {
    format!("c1000000-0000-4000-8000-{n:012x}")
}

/// Draws `ids` as a window would (every tile, every 16 ms) until each has its picture. The time that took.
fn draw_until_complete<C: beebeeb_engine::app::CredentialStores + 'static>(
    store: &Arc<EngineThumbStore<C>>,
    ids: &[String],
    cap: Duration,
) -> Option<Duration> {
    let began = Instant::now();
    loop {
        let here = ids.iter().filter(|id| store.picture(id, ThumbCut::Square).is_some()).count();
        if here == ids.len() {
            return Some(began.elapsed());
        }
        if began.elapsed() > cap {
            println!("PHOTOS screen incomplete: {here} of {} tiles after {:?}", ids.len(), began.elapsed());
            return None;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
}

#[test]
fn the_first_screen_of_photos_draws_while_the_sync_engine_writes() {
    let scale: f64 = std::env::var("BB_BUDGET_SCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let (account, _phrase) = FakeAccount::register(EMAIL, PASSWORD, TEST_PHRASE);
    let account = Arc::new(account);
    let owner = Identity::new(Some(&account.user_id), Some(&account.email));

    // The server: every thumbnail GET takes 50 ms and answers the file's sealed picture; everything else is the account's.
    let rest: Handler = account_handler(account.clone());
    let (at_once, most_at_once, served) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (sealer, plain) = (account.clone(), picture());
    let (at_once_in, most_in, served_in) = (at_once.clone(), most_at_once.clone(), served.clone());
    let api = FakeApi::start(Arc::new(move |req: &Request| {
        if req.method == "GET" && req.path.contains("/thumbnail/") {
            let now = at_once_in.fetch_add(1, Ordering::SeqCst) + 1;
            most_in.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(SERVER_MS));
            let mut parts = req.path.split('?').next().unwrap_or_default().rsplit('/');
            let (_variant, _word, id) = (parts.next(), parts.next(), parts.next().unwrap_or_default());
            let reply = Reply::bytes(200, sealer.seal_thumbnail(id, &plain));
            served_in.fetch_add(1, Ordering::SeqCst);
            at_once_in.fetch_sub(1, Ordering::SeqCst);
            return reply;
        }
        rest(req)
    }));

    let (host, _messages) = ChannelHost::new(|| {});
    let base = tempfile::tempdir().expect("a state folder");
    let _ = beebeeb_engine::state_paths::init_from_app_local_data_dir(&TEST, base.path());
    let state_dir = beebeeb_engine::state_paths::beebeeb_state_dir_for(&TEST).expect("the state folder");
    std::fs::create_dir_all(&state_dir).expect("the state folder");
    let config = EngineConfig {
        account_id: "photos-first-screen-slot".into(),
        state_dir,
        api_base: api.base.clone(),
    };
    let engine = Arc::new(Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the engine opens"));
    engine.restore();

    // The local state: the schema from the engine's own opener, the rows in one transaction. Photos are the newest rows.
    let local = tempfile::tempdir().expect("a folder for the local state");
    let db_path = local.path().join("state.db");
    drop(StateDb::open(&db_path).expect("the local state opens"));
    const INSERT: &str = "INSERT INTO files (file_id, path, status, size_bytes, modified_at, remote_updated_at, parent_id, item_kind)
                          VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, ?6)";
    {
        let mut conn = rusqlite::Connection::open(&db_path).expect("the local state opens");
        let tx = conn.transaction().expect("a transaction");
        {
            let mut insert = tx.prepare(INSERT).expect("the insert");
            for n in 0..ROWS {
                let (id, path, at) = if n < PHOTOS {
                    (photo_id(n), format!("/Invented roll/shot {n:06}.jpg"), 2_000_000_000 - n as i64)
                } else {
                    (format!("d1000000-0000-4000-8000-{n:012x}"), format!("/Invented work/note {n:06}.txt"), 1_000_000 + n as i64)
                };
                insert
                    .execute(rusqlite::params![id, path, FileStatus::CloudOnly.as_str(), 9_000i64, at, ItemKind::File.as_str()])
                    .expect("a row is recorded");
            }
        }
        tx.commit().expect("the rows are kept");
    }
    let db = StateDb::open(&db_path).expect("the local state opens");
    db.set_owner(&owner).expect("the local state is the account's");
    drop(db);
    engine.use_local_state_for_test(db_path.clone());
    engine
        .sign_in_password(EMAIL, Zeroizing::new(PASSWORD.into()))
        .expect("the fake accepts the password");
    engine
        .unlock_with_phrase(Zeroizing::new(TEST_PHRASE.to_string()))
        .expect("the phrase unlocks");

    // The sync engine: its own connection, 200 rows a second, each its own write transaction, the whole run.
    let stop = Arc::new(AtomicBool::new(false));
    let written = Arc::new(AtomicUsize::new(0));
    let writer = {
        let (stop, written, path) = (stop.clone(), written.clone(), db_path.clone());
        std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(&path).expect("the writer's connection");
            conn.busy_timeout(Duration::from_secs(5)).expect("a busy timeout");
            let every = Duration::from_micros(1_000_000 / WRITES_A_SECOND);
            let began = Instant::now();
            let mut n = 0usize;
            while !stop.load(Ordering::SeqCst) {
                let id = format!("e1000000-0000-4000-8000-{n:012x}");
                let path = format!("/Invented work/arriving {n:06}.txt");
                let done = conn.execute(
                    INSERT,
                    rusqlite::params![id, path, FileStatus::CloudOnly.as_str(), 100i64, 3_000_000 + n as i64, ItemKind::File.as_str()],
                );
                if done.is_ok() {
                    written.fetch_add(1, Ordering::SeqCst);
                }
                n += 1;
                // Paced by the clock: a slow write does not lower the rate asked for.
                if let Some(wait) = (every * n as u32).checked_sub(began.elapsed()) {
                    std::thread::sleep(wait);
                }
            }
        })
    };
    std::thread::sleep(Duration::from_millis(300));

    // The Photos window opens: the library is read once, then the first screen is drawn.
    let library = engine.photos_library().expect("the library reads");
    assert_eq!(library.photos.len(), PHOTOS, "the seeded photos");
    let ids: Vec<String> = library.photos.iter().map(|photo| photo.id.clone()).collect();
    let store = EngineThumbStore::new(engine.clone());

    let opens_before = StateDb::read_write_opens();
    let written_before = written.load(Ordering::SeqCst);
    let run_began = Instant::now();
    // A sync check ends while the first screen loads: the library is read again (two full scans on the kept handle).
    let reader = {
        let engine = engine.clone();
        std::thread::spawn(move || {
            let began = Instant::now();
            let read = engine.photos_library().map(|library| library.photos.len());
            (read, began.elapsed())
        })
    };
    let first = draw_until_complete(&store, &ids[..SCREEN], Duration::from_secs(120));
    let (library_read, library_took) = reader.join().expect("the library read ends");
    let first_requests = served.load(Ordering::SeqCst);
    let mut scrolled = Duration::ZERO;
    let mut scrolled_whole = true;
    let mut slowest_screen = Duration::ZERO;
    for screen in 1..=MORE_SCREENS {
        match draw_until_complete(&store, &ids[screen * SCREEN..(screen + 1) * SCREEN], Duration::from_secs(120)) {
            Some(took) => {
                slowest_screen = slowest_screen.max(took);
                scrolled += took;
            }
            None => scrolled_whole = false,
        }
    }
    let run = run_began.elapsed();
    let opens = StateDb::read_write_opens() - opens_before;
    let rows_written = written.load(Ordering::SeqCst) - written_before;
    stop.store(true, Ordering::SeqCst);
    writer.join().expect("the writer ends");

    let first_ms = first.map(|took| took.as_secs_f64() * 1000.0);
    println!(
        "PHOTOS first screen tiles={SCREEN} ms={} (budget {FIRST_SCREEN_BUDGET_MS}) requests={first_requests} library_read_ms={:.0}",
        first_ms.map_or("incomplete".to_string(), |ms| format!("{ms:.0}")),
        library_took.as_secs_f64() * 1000.0,
    );
    println!(
        "PHOTOS run ms={:.0} scrolled_screens={MORE_SCREENS} scrolled_ms={:.0} slowest_screen_ms={:.0} thumbs_served={} inflight_max={} read_write_opens={opens} writer_rows={rows_written} ({:.0}/s)",
        run.as_secs_f64() * 1000.0,
        scrolled.as_secs_f64() * 1000.0,
        slowest_screen.as_secs_f64() * 1000.0,
        served.load(Ordering::SeqCst),
        most_at_once.load(Ordering::SeqCst),
        rows_written as f64 / run.as_secs_f64(),
    );

    assert_eq!(library_read.ok(), Some(PHOTOS), "the library read during the run answered");
    assert!(first.is_some(), "the first screen of {SCREEN} tiles completes");
    assert!(scrolled_whole, "every scrolled screen completes");
    assert!(most_at_once.load(Ordering::SeqCst) <= WORKERS, "never more than {WORKERS} fetches in flight");
    assert_eq!(opens, 0, "a thumbnail opens the state database for changes: {opens} read-write opens during the run");
    if env!("BEEBEEB_OPT_LEVEL") == "0" {
        println!("PHOTOS time budget not held in an unoptimised build (run it with --release)");
        return;
    }
    let first_ms = first_ms.unwrap_or(f64::MAX);
    assert!(
        first_ms <= FIRST_SCREEN_BUDGET_MS * scale,
        "the first screen took {first_ms:.0} ms > {FIRST_SCREEN_BUDGET_MS} ms"
    );
}
