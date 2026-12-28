//! The photo library and thumbnails at the engine (`Engine::photos_library`, `Engine::thumbnail_pixels_for`,
//! `Engine::media_facts_for`, `Engine::set_kept_for`), against the engine's own doubles: two invented accounts on
//! the fake API on loopback, each stored picture encrypted by core's thumbnail sealer under that file's key, a state
//! database of each test's own (`Engine::use_local_state_for_test`) recorded as one account's. Sessions are put in
//! memory as a sign-in and an unlock leave them. Every name, key and pixel is invented.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use super::super::{Engine, EngineConfig};
use super::*;
use crate::account::SessionTransition;
use crate::account_binding::Identity;
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::session::Session;
use crate::signin::memory_store::MemoryCredentials;
use crate::state_db::{FileEntry, FileStatus, ItemKind, StateDb};
use crate::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use crate::test_api::{FakeApi, Handler, Reply, Request};
use beebeeb_types::backup::SystemRole;

type TestEngine = Engine<MemoryCredentials>;

const HARBOUR: &str = "b0000000-0000-4000-8000-000000000601";
const TRAM: &str = "b0000000-0000-4000-8000-000000000602";
const NOTE: &str = "b0000000-0000-4000-8000-000000000603";
const BACKUPS: &str = "b0000000-0000-4000-8000-000000000604";
const PHONE_SHOT: &str = "b0000000-0000-4000-8000-000000000605";
const NO_PICTURE: &str = "b0000000-0000-4000-8000-000000000606";
const WIDE: &str = "b0000000-0000-4000-8000-000000000607";
const BROKEN: &str = "b0000000-0000-4000-8000-000000000608";
const THEIRS: &str = "b0000000-0000-4000-8000-000000000701";

const ANSWER: u8 = 0;
const SERVER_ERROR: u8 = 1;
const SESSION_ENDED: u8 = 2;

/// A picture `w` by `h`: red on its left half, blue on its right, as a PNG.
fn picture(w: u32, h: u32) -> Vec<u8> {
    let image = image::RgbaImage::from_fn(w, h, |x, _| {
        if x < w / 2 {
            image::Rgba([200, 0, 0, 255])
        } else {
            image::Rgba([0, 0, 200, 255])
        }
    });
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    png.into_inner()
}

/// The stored picture of `id`, sealed under `account`'s key for that file.
fn sealed(account: &FakeAccount, id: &str, plain: &[u8]) -> Vec<u8> {
    account.seal_thumbnail(id, plain)
}

/// Holds every thumbnail request until released, and says when one arrived.
#[derive(Default)]
struct Hold {
    on: AtomicBool,
    released: Mutex<bool>,
    wake: Condvar,
    arrived: Mutex<Option<mpsc::Sender<()>>>,
}

impl Hold {
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }

    fn wait(&self) {
        if !self.on.load(Ordering::SeqCst) {
            return;
        }
        if let Some(arrived) = self.arrived.lock().unwrap().as_ref() {
            let _ = arrived.send(());
        }
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.wake.wait(released).unwrap();
        }
    }
}

struct Fake {
    api: FakeApi,
    first: Arc<FakeAccount>,
    second: Arc<FakeAccount>,
    /// How a thumbnail request answers.
    mode: Arc<AtomicU8>,
    hold: Arc<Hold>,
}

fn is_thumbnail(req: &Request) -> bool {
    req.method == "GET" && req.path.contains("/thumbnail/")
}

fn fake(tag: &str) -> Fake {
    let (first, _) = FakeAccount::register(&format!("{tag}-one@example.eu"), "an invented password", TEST_PHRASE);
    let (second, _) = FakeAccount::register(
        &format!("{tag}-two@example.eu"),
        "an invented password",
        "legal winner thank year wave sausage worth useful legal winner thank yellow",
    );
    let (first, second) = (Arc::new(first), Arc::new(second));
    for (id, name) in [
        (HARBOUR, "Invented harbour.jpg"),
        (NO_PICTURE, "Invented plain.jpg"),
        (WIDE, "Invented wide.jpg"),
        (BROKEN, "Invented broken.jpg"),
    ] {
        first.add_file_with_content(id, None, name, b"not read here");
    }
    second.add_file_with_content(THEIRS, None, "Second account shot.jpg", b"not read here");
    // What the server stores per (owner's token, file, size): the sealed pictures.
    let stored: Vec<(String, String, Vec<u8>)> = vec![
        (
            first.session_token.clone(),
            format!("{HARBOUR}/thumbnail/medium"),
            sealed(&first, HARBOUR, &picture(40, 20)),
        ),
        (
            first.session_token.clone(),
            format!("{HARBOUR}/thumbnail/small"),
            sealed(&first, HARBOUR, &picture(40, 20)),
        ),
        (
            first.session_token.clone(),
            format!("{HARBOUR}/thumbnail/large"),
            sealed(&first, HARBOUR, &picture(40, 20)),
        ),
        (
            first.session_token.clone(),
            format!("{WIDE}/thumbnail/medium"),
            sealed(&first, WIDE, &picture(MAX_SIDE + 1, 2)),
        ),
        (
            first.session_token.clone(),
            format!("{BROKEN}/thumbnail/medium"),
            sealed(&first, BROKEN, b"these bytes are no picture"),
        ),
        (
            second.session_token.clone(),
            format!("{THEIRS}/thumbnail/medium"),
            sealed(&second, THEIRS, &picture(8, 8)),
        ),
    ];
    let (one, two): (Handler, Handler) = (account_handler(first.clone()), account_handler(second.clone()));
    let second_token = second.session_token.clone();
    let (mode, hold) = (Arc::new(AtomicU8::new(ANSWER)), Arc::new(Hold::default()));
    let (mode_in, hold_in) = (mode.clone(), hold.clone());
    let api = FakeApi::start(Arc::new(move |req: &Request| {
        if is_thumbnail(req) {
            hold_in.wait();
            match mode_in.load(Ordering::SeqCst) {
                SERVER_ERROR => return Reply::json(500, serde_json::json!({ "error": "a server body" })),
                SESSION_ENDED => return Reply::json(401, serde_json::json!({ "error": "a server body" })),
                _ => {}
            }
            // Only the owner's token is answered with a picture.
            let found = stored
                .iter()
                .find(|(token, path, _)| req.bearer() == Some(token.as_str()) && req.path.ends_with(path.as_str()));
            return match found {
                Some((_, _, blob)) => Reply::bytes(200, blob.clone()),
                None => Reply::json(404, serde_json::json!({ "error": "a server body" })),
            };
        }
        if req.bearer() == Some(second_token.as_str()) {
            two(req)
        } else {
            one(req)
        }
    }));
    Fake {
        api,
        first,
        second,
        mode,
        hold,
    }
}

static NEXT_SLOT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn engine_at(base: &str) -> Arc<TestEngine> {
    let state_dir = crate::state_paths::init_for_test();
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        // Its own account directory: the preview store of one test is never another's.
        account_id: format!("an-invented-photos-slot-{}", NEXT_SLOT.fetch_add(1, Ordering::SeqCst)),
        state_dir,
        api_base: base.to_string(),
    };
    Arc::new(Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the handle opens"))
}

/// A session in memory, as a sign-in and an unlock of `account` leave it.
fn signed_in(engine: &TestEngine, account: &FakeAccount) {
    let _writes = engine.writes.write().unwrap();
    engine
        .acct
        .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
    *engine.acct.session.lock().unwrap() = Some(Session {
        token: account.session_token.clone(),
        master_key: account.master_key,
        email: Some(account.email.clone()),
    });
    engine.remember_session_user_id(Some(account.user_id.clone()));
    engine.set_auth_present(true);
}

fn row(db: &StateDb, id: &str, path: &str, modified: i64, status: FileStatus, folder: bool) {
    let entry = FileEntry {
        file_id: id.into(),
        path: path.into(),
        status,
        size_bytes: if folder { 0 } else { 1_000 },
        modified_at: modified,
        content_hash: None,
        remote_updated_at: modified,
        parent_id: None,
        item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
    };
    db.upsert_file_with_contract(&entry, |contract| contract.item_kind = entry.item_kind.clone())
        .unwrap();
}

/// A state database recorded as `owner`'s, and the engine reading it.
fn local_state(engine: &TestEngine, owner: &FakeAccount) -> (tempfile::TempDir, StateDb) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    row(
        &db,
        HARBOUR,
        "Trip/Invented harbour.jpg",
        300,
        FileStatus::CloudOnly,
        false,
    );
    row(&db, TRAM, "Trip/Invented tram.mov", 500, FileStatus::Uploading, false);
    row(&db, NOTE, "Trip/Invented note.txt", 900, FileStatus::CloudOnly, false);
    row(&db, BACKUPS, "Backups", 100, FileStatus::CloudOnly, true);
    db.set_system_role(BACKUPS, Some(SystemRole::BackupsRoot)).unwrap();
    row(
        &db,
        PHONE_SHOT,
        "Backups/Invented phone/Camera/Invented shot.heic",
        400,
        FileStatus::Local,
        false,
    );
    for id in [NO_PICTURE, WIDE, BROKEN, THEIRS] {
        row(&db, id, &format!("Other/{id}.jpg"), 10, FileStatus::CloudOnly, false);
    }
    db.set_recursive_pin(PHONE_SHOT, true, 1).unwrap();
    db.set_owner(&Identity::new(Some(&owner.user_id), Some(&owner.email)))
        .unwrap();
    engine.use_local_state_for_test(path);
    (dir, db)
}

fn thumbnail_requests(fake: &Fake) -> usize {
    fake.api.requests().iter().filter(|req| is_thumbnail(req)).count()
}

fn pixel(pixels: &ThumbPixels, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * pixels.width + x) * 4) as usize;
    pixels.rgba[at..at + 4].try_into().unwrap()
}

#[test]
fn the_library_is_the_photos_and_videos_of_the_local_state_newest_first() {
    let fake = fake("library");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);

    let library = engine.photos_library().expect("the library");
    assert_eq!(library.session, engine.session_turn());
    let ids: Vec<&str> = library.photos.iter().map(|photo| photo.id.as_str()).collect();
    // Newest first; the note and the folder are no photos. The four at the same second: by path.
    assert_eq!(&ids[..3], [TRAM, PHONE_SHOT, HARBOUR]);
    assert_eq!(ids.len(), 7);
    assert!(!ids.contains(&NOTE) && !ids.contains(&BACKUPS));

    let tram = &library.photos[0];
    assert!(tram.video && tram.uploading && !tram.kept && !tram.on_this_pc);
    assert_eq!(tram.name, "Invented tram.mov");
    assert_eq!(tram.folders, ["Trip"]);
    assert_eq!((tram.bytes, tram.modified_at, tram.versions), (1_000, 500, 1));
    assert_eq!(tram.device, None);

    let shot = &library.photos[1];
    assert!(!shot.video && shot.kept && shot.on_this_pc && !shot.uploading);
    assert_eq!(shot.device.as_deref(), Some("Invented phone"));
    assert_eq!(shot.folders, ["Backups", "Invented phone", "Camera"]);

    // A `{:?}` prints no name and no path.
    let printed = format!("{library:?} {tram:?}");
    assert!(!printed.contains("Invented") && !printed.contains("Trip"), "{printed}");
}

/// fa2-photos: a state whose photos have the given modified times and, where a list carried it, the server's creation
/// time (the date the uploading device gave: for an iPhone's backup the capture time).
fn dated_state(
    engine: &TestEngine,
    owner: &FakeAccount,
    photos: &[(&str, &str, i64, Option<i64>)],
) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    for (id, name, modified, created) in photos {
        row(
            &db,
            id,
            &format!("Backups/Invented phone/Camera/{name}"),
            *modified,
            FileStatus::CloudOnly,
            false,
        );
        if let Some(created) = created {
            db.set_server_created_at(id, *created).unwrap();
        }
    }
    db.set_owner(&Identity::new(Some(&owner.user_id), Some(&owner.email)))
        .unwrap();
    engine.use_local_state_for_test(path);
    dir
}

/// fa2-photos (run 2 of the VM lane): after the thumbnails of 580 photos were replaced they all sat under "Today",
/// because the library was dated by the row's modified time. It is dated by when the photo was taken; a row no list
/// gave a creation time keeps its modified time as the stand-in, never the other way round.
#[test]
fn the_library_is_dated_by_when_a_photo_was_taken_not_by_when_its_row_changed() {
    const A: &str = "b0000000-0000-4000-8000-000000000a01";
    const B: &str = "b0000000-0000-4000-8000-000000000a02";
    const C: &str = "b0000000-0000-4000-8000-000000000a03";
    const D: &str = "b0000000-0000-4000-8000-000000000a04";
    let fake = fake("library-taken");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    // Every row changed "today" (9_000 and up) but A, B and D were taken long before; C has no taken date.
    let _state = dated_state(
        &engine,
        &fake.first,
        &[
            (A, "a.heic", 9_500, Some(100)),
            (B, "b.heic", 9_400, Some(300)),
            (C, "c.heic", 7_000, None),
            (D, "d.heic", 9_900, Some(5_000)),
        ],
    );
    let library = engine.photos_library().expect("the library");
    let order: Vec<&str> = library.photos.iter().map(|photo| photo.id.as_str()).collect();
    // C has no taken date: its own 7,000 stands in. D 5,000, then B 300, then A 100: not 9,900, 9,500, 9,400.
    assert_eq!(order, [C, D, B, A]);
    let by_id = |id: &str| library.photos.iter().find(|photo| photo.id == id).unwrap();
    assert_eq!(
        (by_id(A).date(), by_id(A).taken_at, by_id(A).modified_at),
        (100, Some(100), 9_500)
    );
    assert!(by_id(A).date_is_taken());
    assert_eq!(
        (by_id(C).date(), by_id(C).taken_at, by_id(C).modified_at),
        (7_000, None, 7_000)
    );
    assert!(!by_id(C).date_is_taken(), "C's date is its modified time standing in");
}

/// fa2-photos: a thumbnail replaced or any other server operation changes the row's modified time, never the taken
/// date: the photo stays where it was.
#[test]
fn a_row_touched_after_the_list_stays_where_its_taken_date_puts_it() {
    const A: &str = "b0000000-0000-4000-8000-000000000b01";
    const B: &str = "b0000000-0000-4000-8000-000000000b02";
    let fake = fake("library-touched");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let state = dated_state(
        &engine,
        &fake.first,
        &[(A, "a.heic", 500, Some(1_000)), (B, "b.heic", 600, Some(2_000))],
    );
    let before: Vec<String> = engine
        .photos_library()
        .unwrap()
        .photos
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(before, [B, A]);
    // Everything touched "now": the modified time of A jumps far past B's.
    let db = StateDb::open(state.path().join("state.db")).unwrap();
    row(
        &db,
        A,
        "Backups/Invented phone/Camera/a.heic",
        9_999_999,
        FileStatus::CloudOnly,
        false,
    );
    let after: Vec<String> = engine
        .photos_library()
        .unwrap()
        .photos
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(after, [B, A], "a touched row did not move");
}

#[test]
fn the_library_answers_nothing_signed_out_or_for_another_accounts_state() {
    let fake = fake("library-refused");
    let engine = engine_at(&fake.api.base);
    assert_eq!(engine.photos_library().unwrap_err(), LocalStateRefused::SignedOut);
    signed_in(&engine, &fake.second);
    let _state = local_state(&engine, &fake.first);
    assert_eq!(engine.photos_library().unwrap_err(), LocalStateRefused::OtherAccount);
}

#[test]
fn a_thumbnail_is_decrypted_in_memory_and_cut_as_asked() {
    let fake = fake("pixels");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, db) = local_state(&engine, &fake.first);
    let session = engine.session_turn();

    // The stored picture is 40 by 20, red left and blue right. The square is its middle 20 by 20.
    let square = engine
        .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
        .expect("the square");
    assert_eq!((square.width, square.height, square.rgba.len()), (20, 20, 20 * 20 * 4));
    assert_eq!(square.session, session);
    assert_eq!(pixel(&square, 0, 0), [200, 0, 0, 255]);
    assert_eq!(pixel(&square, 19, 19), [0, 0, 200, 255]);

    // The strip: upright, 36 by 52 of the middle (13 wide at 20 high).
    let strip = engine
        .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Strip)
        .expect("the strip");
    assert_eq!((strip.width, strip.height), (13, 20));

    // The whole picture, at its own proportions.
    let whole = engine
        .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Whole)
        .expect("the whole");
    assert_eq!((whole.width, whole.height), (40, 20));
    assert_eq!(pixel(&whole, 0, 0), [200, 0, 0, 255]);
    assert_eq!(pixel(&whole, 39, 0), [0, 0, 200, 255]);

    let asked: Vec<String> = fake
        .api
        .requests()
        .iter()
        .filter(|req| is_thumbnail(req))
        .map(|req| req.path.rsplit('/').next().unwrap().to_string())
        .collect();
    // The strip is cut from the medium picture the square kept (dm-156): one request each.
    assert_eq!(asked, ["medium", "large"]);

    // Nothing about the file is recorded, and a `{:?}` prints no pixel.
    assert_eq!(db.get_file(HARBOUR).unwrap().unwrap().status, FileStatus::CloudOnly);
    assert_eq!(db.kept_rows().unwrap().len(), 1, "only the row the test kept");
    assert!(!format!("{square:?}").contains("200"));
}

/// Fix-all C1: a thumbnail only reads the local state, so it goes through the kept read handle. A read-write open
/// per tile (the journal mode, `BEGIN IMMEDIATE` and the schema migration) queues behind the sync engine's writes:
/// with a writer holding the write lock, such an open waits out its 5 s and the tile is refused as `Failed`.
#[test]
fn fixall_c1_a_thumbnail_is_read_while_the_sync_engine_holds_the_write_lock() {
    let fake = fake("c1-write-lock");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (dir, _db) = local_state(&engine, &fake.first);
    let session = engine.session_turn();

    // The sync engine in the middle of a write: another connection holds the database's one write lock.
    let writer = rusqlite::Connection::open(dir.path().join("state.db")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    writer
        .execute(
            "UPDATE files SET modified_at = modified_at WHERE file_id = ?1",
            [NOTE],
        )
        .unwrap();

    let began = std::time::Instant::now();
    let square = engine.thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square);
    let took = began.elapsed();
    assert!(
        square.is_ok(),
        "a thumbnail is a read: it is not refused behind a write ({:?} after {took:?})",
        square.as_ref().err()
    );
    assert!(took < Duration::from_secs(2), "it did not wait on the write lock: {took:?}");
    // The kept picture (dm-156) is read the same way: still no wait, and no second request.
    let began = std::time::Instant::now();
    engine
        .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
        .expect("the kept picture");
    assert!(began.elapsed() < Duration::from_secs(2));
    assert_eq!(thumbnail_requests(&fake), 1);
    writer.execute_batch("ROLLBACK").unwrap();
}

/// Fix-all C1, the source pin: the thumbnail path asks for the read handle, never a handle for changes.
#[test]
fn fixall_c1_the_thumbnail_path_opens_no_handle_for_changes() {
    let source = include_str!("photos_api.rs");
    let start = source.find("pub fn thumbnail_pixels_for(").expect("the function");
    let end = start + source[start..].find("\n    pub fn ").expect("the next function");
    let body = &source[start..end];
    assert!(body.contains("self.local_state()"));
    // The one write a shared-folder tile may need (the folder's custody row, once per folder) is the only user of
    // a handle for changes, and it is asked for only when `custody_write_due` says so.
    assert!(!body.contains("local_state_for_work"));
    assert_eq!(body.matches("local_state_for_changes").count(), 1);
    assert!(body.contains("if writes_custody {"));
}

#[test]
fn dm156_a_second_thumbnail_of_the_same_version_makes_no_server_request() {
    let fake = fake("kept");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, db) = local_state(&engine, &fake.first);
    // A version of its own (see the relaunch test): the store keeps the newest.
    row(&db, HARBOUR, "Trip/Invented harbour.jpg", 600, FileStatus::CloudOnly, false);
    let session = engine.session_turn();

    let first = engine
        .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
        .expect("fetched");
    assert_eq!(thumbnail_requests(&fake), 1);
    let again = engine
        .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
        .expect("from the store");
    assert_eq!(thumbnail_requests(&fake), 1, "the second look makes no request");
    assert_eq!((again.width, again.height), (first.width, first.height));
    assert_eq!(pixel(&again, 0, 0), [200, 0, 0, 255]);

    // A new version of the file: the kept picture is stale, so it is asked for again.
    row(&db, HARBOUR, "Trip/Invented harbour.jpg", 601, FileStatus::CloudOnly, false);
    engine
        .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
        .expect("fetched again");
    assert_eq!(thumbnail_requests(&fake), 2);
}

/// The row of `HARBOUR` at `path`, changed at `modified`, holding the content `version`.
fn harbour_at(db: &StateDb, path: &str, modified: i64, version: i64) {
    let entry = FileEntry {
        file_id: HARBOUR.into(),
        path: path.into(),
        status: FileStatus::CloudOnly,
        size_bytes: 1_000,
        modified_at: modified,
        content_hash: None,
        remote_updated_at: modified,
        parent_id: None,
        item_kind: ItemKind::File,
    };
    db.upsert_file_with_contract(&entry, |contract| {
        contract.item_kind = ItemKind::File;
        contract.current_version = version;
    })
    .unwrap();
}

#[test]
fn a_renamed_photo_keeps_its_picture_and_a_new_content_is_fetched() {
    let fake = fake("renamed");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, db) = local_state(&engine, &fake.first);
    let session = engine.session_turn();
    let look = || {
        engine
            .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
            .expect("a picture");
        thumbnail_requests(&fake)
    };
    harbour_at(&db, "Trip/Invented harbour.jpg", 800, 4);
    assert_eq!(look(), 1, "fetched once");
    harbour_at(&db, "Summer/Invented quay.jpg", 801, 4);
    assert_eq!(look(), 1, "the same content under another name makes no request");
    harbour_at(&db, "Summer/Invented quay.jpg", 802, 5);
    assert_eq!(look(), 2, "a new content is asked for");
}

#[test]
fn a_picture_kept_without_a_content_number_gets_it_when_it_is_looked_at() {
    let fake = fake("numbered");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, db) = local_state(&engine, &fake.first);
    let session = engine.session_turn();
    let kept = StoredPicture {
        version: 800,
        content_version: 0,
        slot: PictureSlot::Medium,
        format: PictureFormat::Png,
        px: 40,
        server_bytes: None,
        bytes: Zeroizing::new(picture(40, 20)),
    };
    engine.keep_picture_for(session, HARBOUR, kept).expect("kept");
    let look = || {
        engine
            .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
            .expect("the kept picture");
        thumbnail_requests(&fake)
    };
    harbour_at(&db, "Trip/Invented harbour.jpg", 800, 4);
    assert_eq!(look(), 0, "found by its time");
    harbour_at(&db, "Summer/Invented quay.jpg", 801, 4);
    assert_eq!(look(), 0, "found by the number it was given");
}

#[test]
fn dm156_after_a_relaunch_100_tiles_draw_from_the_disk_with_no_request() {
    let fake = fake("relaunch");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, db) = local_state(&engine, &fake.first);
    // A version of its own: the tests share one state directory and one account key, and the store keeps the newest.
    row(&db, HARBOUR, "Trip/Invented harbour.jpg", 700, FileStatus::CloudOnly, false);
    let session = engine.session_turn();
    engine
        .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
        .expect("fetched once");
    assert_eq!(thumbnail_requests(&fake), 1);

    // A relaunch: a new handle over the same state directory and account, the disk as it was left.
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: engine.config.account_id.clone(),
        state_dir: engine.config.state_dir.clone(),
        api_base: fake.api.base.clone(),
    };
    let again: Arc<TestEngine> =
        Arc::new(Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the handle opens"));
    signed_in(&again, &fake.first);
    let path = _dir.path().join("state.db");
    again.use_local_state_for_test(path);
    let session = again.session_turn();
    for _ in 0..100 {
        again
            .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
            .expect("from the disk");
    }
    assert_eq!(thumbnail_requests(&fake), 1, "100 tiles, no new request");
}

#[test]
fn a_file_with_no_stored_picture_and_another_accounts_file_hand_over_nothing() {
    let fake = fake("none");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    let session = engine.session_turn();
    let ask = |id: &str| engine.thumbnail_pixels_for(session, id, ThumbCut::Square).map(|_| ());

    assert_eq!(ask(NO_PICTURE), Err(ThumbRefused::NoThumbnail));
    // The second account's file, by its id, under the first account's session: as if it did not exist.
    assert_eq!(ask(THEIRS), Err(ThumbRefused::NoThumbnail));
    // And the second account does get its own.
    signed_in(&engine, &fake.second);
    let _theirs = local_state(&engine, &fake.second);
    let theirs = engine
        .thumbnail_pixels_for(engine.session_turn(), THEIRS, ThumbCut::Square)
        .expect("the owner's picture");
    assert_eq!((theirs.width, theirs.height), (8, 8));
}

#[test]
fn a_picture_too_wide_or_that_does_not_decode_is_refused() {
    let fake = fake("unreadable");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    let session = engine.session_turn();
    let ask = |id: &str| engine.thumbnail_pixels_for(session, id, ThumbCut::Square).map(|_| ());
    assert_eq!(ask(WIDE), Err(ThumbRefused::Unreadable));
    assert_eq!(ask(BROKEN), Err(ThumbRefused::Unreadable));
    // A picture that decodes, in more bytes than are read at all.
    let mut padded = picture(4, 4);
    padded.resize(MAX_ENCODED + 1, 0);
    assert!(cut_pixels(&padded[..MAX_ENCODED], ThumbCut::Whole).is_some());
    assert!(cut_pixels(&padded, ThumbCut::Whole).is_none());
    // At the limit it decodes.
    assert!(cut_pixels(&picture(MAX_SIDE, 2), ThumbCut::Whole).is_some());
    // A square is handed over no larger than its cap.
    let (w, h, _) = cut_pixels(&picture(MAX_SQUARE * 2, MAX_SQUARE * 3), ThumbCut::Square).unwrap();
    assert_eq!((w, h), (MAX_SQUARE, MAX_SQUARE));
    // The large square keeps the same middle at the size the stored picture holds it.
    let (w, h, _) = cut_pixels(&picture(MAX_SQUARE * 2, MAX_SQUARE * 3), ThumbCut::SquareLarge).unwrap();
    assert_eq!((w, h), (640, 640));
    // And a whole picture no wider than its cap, at its own proportions.
    let (w, h, _) = cut_pixels(&picture(MAX_WHOLE * 2, MAX_WHOLE / 2), ThumbCut::Whole).unwrap();
    assert_eq!((w, h), (MAX_WHOLE, MAX_WHOLE / 4));
}

#[test]
fn a_refusal_of_the_server_has_its_kind() {
    let fake = fake("kinds");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    let session = engine.session_turn();
    let ask = || {
        engine
            .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
            .map(|_| ())
    };
    fake.mode.store(SERVER_ERROR, Ordering::SeqCst);
    assert_eq!(ask(), Err(ThumbRefused::Failed));
    fake.mode.store(SESSION_ENDED, Ordering::SeqCst);
    assert_eq!(ask(), Err(ThumbRefused::SessionEnded));
    fake.mode.store(ANSWER, Ordering::SeqCst);
    assert_eq!(ask(), Ok(()));
}

#[test]
fn a_thumbnail_asked_for_an_earlier_session_sends_nothing() {
    let fake = fake("earlier");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    let earlier = engine.session_turn();
    // The same account signs in again: another session.
    signed_in(&engine, &fake.first);
    assert_ne!(earlier, engine.session_turn());
    assert_eq!(
        engine
            .thumbnail_pixels_for(earlier, HARBOUR, ThumbCut::Square)
            .map(|_| ()),
        Err(ThumbRefused::NotSignedIn)
    );
    assert_eq!(thumbnail_requests(&fake), 0);
}

#[test]
fn a_thumbnail_whose_session_ends_while_it_is_fetched_is_not_handed_over() {
    let fake = fake("ends");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    let session = engine.session_turn();
    let (arrived, at_server) = mpsc::channel();
    *fake.hold.arrived.lock().unwrap() = Some(arrived);
    fake.hold.on.store(true, Ordering::SeqCst);

    let (done, has_ended) = mpsc::channel();
    let worker = {
        let engine = engine.clone();
        std::thread::spawn(move || {
            let answer = engine
                .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
                .map(|_| ());
            let _ = done.send(());
            answer
        })
    };
    at_server.recv().expect("the request reached the server");
    // Another account signs in while the server holds the answer: the fetch is dropped without waiting for it.
    signed_in(&engine, &fake.second);
    let dropped = has_ended.recv_timeout(Duration::from_secs(10)).is_ok();
    fake.hold.release();
    let answer = worker.join().unwrap();
    assert!(dropped, "the fetch ended while the server still held its answer");
    assert!(
        matches!(answer, Err(ThumbRefused::NotSignedIn)),
        "nothing of the first session is handed over: {answer:?}"
    );
}

#[test]
fn a_file_this_pc_is_uploading_has_no_picture_yet_and_nothing_is_asked() {
    let fake = fake("uploading");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, db) = local_state(&engine, &fake.first);
    row(
        &db,
        HARBOUR,
        "Trip/Invented harbour.jpg",
        300,
        FileStatus::Uploading,
        false,
    );
    let session = engine.session_turn();
    assert_eq!(
        engine
            .thumbnail_pixels_for(session, HARBOUR, ThumbCut::Square)
            .map(|_| ()),
        Err(ThumbRefused::NoThumbnail)
    );
    assert_eq!(
        thumbnail_requests(&fake),
        0,
        "the previous version's picture is not fetched"
    );
}

#[test]
fn a_videos_length_is_read_only_from_a_copy_on_this_pc_and_only_for_the_session_asked() {
    let fake = fake("length");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    let session = engine.session_turn();
    // Online only, and a photo that is on this PC: nothing is read, nothing is downloaded.
    assert_eq!(engine.video_seconds_for(session, TRAM), Ok(None));
    assert_eq!(engine.video_seconds_for(session, PHONE_SHOT), Ok(None));
    assert_eq!(fake.api.requests().len(), 0);
    signed_in(&engine, &fake.first);
    assert_eq!(
        engine.video_seconds_for(session, TRAM),
        Err(LocalStateRefused::SessionChanged)
    );
}

#[test]
fn the_head_of_a_copy_says_a_pictures_size() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("Trip")).unwrap();
    std::fs::write(dir.path().join("Trip").join("shot.png"), picture(31, 17)).unwrap();
    let facts = facts_of_copy(dir.path(), "Trip/shot.png", false);
    assert_eq!((facts.width, facts.height), (Some(31), Some(17)));
    // A path that leaves the folder, and a file that is not there: nothing.
    assert_eq!(facts_of_copy(dir.path(), "../shot.png", false), PhotoMeta::default());
    assert_eq!(facts_of_copy(dir.path(), "Trip/none.png", false), PhotoMeta::default());
}

/// A minimal MP4 head: `ftyp`, then `moov/mvhd` saying `seconds` long (time scale 1000).
fn mp4_head(seconds: u32) -> Vec<u8> {
    let boxed = |kind: &[u8; 4], body: &[u8]| {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    };
    let mut mvhd = vec![0u8; 100];
    mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
    mvhd[16..20].copy_from_slice(&(seconds * 1000).to_be_bytes());
    let mut head = boxed(b"ftyp", b"isom\0\0\0\0isom");
    head.extend(boxed(b"moov", &boxed(b"mvhd", &mvhd)));
    head
}

#[test]
fn video_seconds_of_a_dehydrated_placeholder_reads_nothing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("Trip")).unwrap();
    std::fs::write(dir.path().join("Trip").join("tram.mp4"), mp4_head(42)).unwrap();
    // The control: a plain copy that is wholly here says its length.
    let here = facts_of_copy(dir.path(), "Trip/tram.mp4", true);
    assert_eq!(
        here.duration_seconds,
        Some(42),
        "the instrument reads a copy that is here"
    );
    // A copy that is not a plain file here (a link to bytes elsewhere stands in for a placeholder, which this
    // platform cannot make; on Windows the same check refuses an offline or recall-on-open file): nothing is
    // opened, so nothing is downloaded.
    #[cfg(unix)]
    {
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("real.mp4"), mp4_head(42)).unwrap();
        std::os::unix::fs::symlink(
            elsewhere.path().join("real.mp4"),
            dir.path().join("Trip").join("link.mp4"),
        )
        .unwrap();
        assert_eq!(
            facts_of_copy(dir.path(), "Trip/link.mp4", true),
            PhotoMeta::default(),
            "a copy that is not wholly a plain file here reads nothing"
        );
    }
    // A folder where the file was: nothing.
    std::fs::create_dir(dir.path().join("Trip").join("dir.mp4")).unwrap();
    assert_eq!(facts_of_copy(dir.path(), "Trip/dir.mp4", true), PhotoMeta::default());
    // A picture's size is not gated by this (the same read as before).
    std::fs::write(dir.path().join("Trip").join("shot.png"), picture(31, 17)).unwrap();
    assert_eq!(facts_of_copy(dir.path(), "Trip/shot.png", false).width, Some(31));
}

/// A library of 8,816 photos among 10,816 files reads in a constant number of SQL statements (no query per photo).
/// It counts statements, not time: a wall-clock bound fails on a loaded machine.
#[test]
fn large_library_reads_without_a_query_per_photo() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    for i in 0..10_816 {
        let (name, folder) = if i < 8_816 { ("jpg", "Camera") } else { ("txt", "Docs") };
        row(
            &db,
            &format!("c0000000-0000-4000-8000-{i:012}"),
            &format!("{folder}/f{i}.{name}"),
            i64::from(i),
            FileStatus::CloudOnly,
            false,
        );
    }
    static STATEMENTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    db.hold_lock_for_test()
        .trace_v2(
            rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
            Some(|_event: rusqlite::trace::TraceEvent<'_>| {
                STATEMENTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }),
        )
        .unwrap();
    let photos = library(&db, &[]).expect("library");
    let statements = STATEMENTS.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(photos.len(), 8_816);
    assert!(photos.iter().all(|p| p.versions >= 1));
    assert!(statements > 0, "the instrument: the trace saw the read");
    assert!(statements <= 10, "library ran {statements} statements for 8,816 photos");
}

/// Dm-72: on a Mac a kept photo's copy is Finder's (the engine's own folder holds none since dm-71): the lookup
/// answers it, and its bytes are read from there. A photo that is online only has none, whatever Finder shows at its
/// place; a copy over the limit has none; and after a newer version came in, Finder's older copy is not the picture
/// until the system has fetched it again. Nothing is asked of Beebeeb.
#[test]
fn dm72_on_a_mac_a_kept_photos_copy_is_finders_and_an_online_only_photo_has_none() {
    use crate::file_provider_port::{FinderCopiesPort, with_finder_copies};
    let fake = fake("finders");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (dir, db) = local_state(&engine, &fake.first);
    let session = engine.session_turn();
    let finder = dir.path().join("Finder");
    std::fs::create_dir_all(&finder).unwrap();
    let (kept, online_only) = (finder.join("Invented shot.heic"), finder.join("Invented harbour.jpg"));
    std::fs::write(&kept, b"the kept photo's bytes").unwrap();
    std::fs::write(&online_only, b"").unwrap();
    let port = Arc::new(FinderCopiesPort::default());
    port.put(PHONE_SHOT, &kept);
    port.put(HARBOUR, &online_only);
    const LIMIT: u64 = 1 << 20;

    // Not a Mac: the engine's own folder holds no copy of it.
    assert!(
        engine
            .local_picture_copy_for(session, PHONE_SHOT, LIMIT)
            .unwrap()
            .is_none()
    );
    with_finder_copies(port.clone(), || {
        let copy = engine
            .local_picture_copy_for(session, PHONE_SHOT, LIMIT)
            .unwrap()
            .expect("Finder's copy of the kept photo");
        assert_eq!(copy.version, 400);
        assert_eq!(
            &**copy.read().expect("read from Finder's copy"),
            b"the kept photo's bytes"
        );
        assert!(
            engine
                .local_picture_copy_for(session, HARBOUR, LIMIT)
                .unwrap()
                .is_none(),
            "online only: no copy"
        );
        assert!(
            engine.local_picture_copy_for(session, PHONE_SHOT, 4).unwrap().is_none(),
            "over the limit"
        );
        // Another device's version came in: Finder's copy is the older one.
        let mut contract = db.get_file_contract_state(PHONE_SHOT).unwrap().unwrap();
        contract.current_version = 2;
        contract.local_base_version = 1;
        contract.local_hash = Some("an-older-versions-hash".into());
        db.set_file_contract_state(&contract).unwrap();
        assert!(
            engine
                .local_picture_copy_for(session, PHONE_SHOT, LIMIT)
                .unwrap()
                .is_none(),
            "behind: not read as the current version"
        );
        // Finder evicted it meanwhile: the copy handed out before reads nothing.
        std::fs::remove_file(&kept).unwrap();
        assert!(copy.read().is_none());
    });
    assert_eq!(fake.api.requests().len(), 0, "nothing is asked of Beebeeb");
}

/// C2 (0.9.0-mac.46: 55 % of the thumbnail requests answered 404, asked again at every look and every fill pass):
/// a 404 of the medium thumbnail is remembered for the session, at the file's version.
#[test]
fn c2_a_404_is_not_asked_again_in_the_session_until_the_file_or_its_flag_changes() {
    let fake = fake("c2-404");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, db) = local_state(&engine, &fake.first);
    let session = engine.session_turn();
    let ask = || engine.thumbnail_pixels_for(session, NO_PICTURE, ThumbCut::Square).map(|_| ());

    assert_eq!(ask(), Err(ThumbRefused::NoThumbnail));
    assert_eq!(thumbnail_requests(&fake), 1, "the first look asks the server");
    for _ in 0..5 {
        assert_eq!(ask(), Err(ThumbRefused::NoThumbnail));
    }
    assert_eq!(thumbnail_requests(&fake), 1, "a 404 is not asked again");
    // The strip is the same stored picture (medium): not asked either.
    assert_eq!(
        engine.thumbnail_pixels_for(session, NO_PICTURE, ThumbCut::Strip).map(|_| ()),
        Err(ThumbRefused::NoThumbnail)
    );
    assert_eq!(thumbnail_requests(&fake), 1);

    // The file changed: what was remembered was of the version before.
    row(&db, NO_PICTURE, &format!("Other/{NO_PICTURE}.jpg"), 11, FileStatus::CloudOnly, false);
    assert_eq!(ask(), Err(ThumbRefused::NoThumbnail));
    assert_eq!(thumbnail_requests(&fake), 2, "a new version is asked for once");
    assert_eq!(ask(), Err(ThumbRefused::NoThumbnail));
    assert_eq!(thumbnail_requests(&fake), 2);

    // The server said it has one now (another device sent it; the sync wrote the row's flag): asked again.
    assert!(db.set_server_has_thumbnail(NO_PICTURE, true).unwrap());
    assert_eq!(ask(), Err(ThumbRefused::NoThumbnail));
    assert_eq!(thumbnail_requests(&fake), 3, "the row's flag changed since the 404");

    // Another session of the same account starts with nothing remembered.
    signed_in(&engine, &fake.first);
    let _again = local_state(&engine, &fake.first);
    assert_eq!(
        engine
            .thumbnail_pixels_for(engine.session_turn(), NO_PICTURE, ThumbCut::Square)
            .map(|_| ()),
        Err(ThumbRefused::NoThumbnail)
    );
    assert_eq!(thumbnail_requests(&fake), 4, "a new session asks once");
}

/// C2: a row the server's listing said has no thumbnail (`files.has_thumbnail` = 0 at its version, dc-168) is not
/// fetched at all; one it said has one is, and a failure that is no 404 is not remembered.
#[test]
fn c2_a_row_the_server_said_has_no_thumbnail_costs_no_request() {
    let fake = fake("c2-flag");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, db) = local_state(&engine, &fake.first);
    let session = engine.session_turn();
    let ask = |id: &str| engine.thumbnail_pixels_for(session, id, ThumbCut::Square).map(|_| ());

    assert!(db.set_server_has_thumbnail(NO_PICTURE, false).unwrap());
    assert!(engine.medium_thumbnail_known_absent_for(session, NO_PICTURE));
    for _ in 0..3 {
        assert_eq!(ask(NO_PICTURE), Err(ThumbRefused::NoThumbnail));
    }
    assert_eq!(thumbnail_requests(&fake), 0, "the row said none: no request");

    // The flag says there is one: fetched as before.
    assert!(db.set_server_has_thumbnail(HARBOUR, true).unwrap());
    assert!(!engine.medium_thumbnail_known_absent_for(session, HARBOUR));
    ask(HARBOUR).expect("the picture");
    assert_eq!(thumbnail_requests(&fake), 1);

    // The server said it has one after all: asked.
    assert!(db.set_server_has_thumbnail(NO_PICTURE, true).unwrap());
    assert!(!engine.medium_thumbnail_known_absent_for(session, NO_PICTURE));
    assert_eq!(ask(NO_PICTURE), Err(ThumbRefused::NoThumbnail));
    assert_eq!(thumbnail_requests(&fake), 2);
    assert!(engine.medium_thumbnail_known_absent_for(session, NO_PICTURE), "the 404 is remembered");

    // A server error is no "none": asked again each time, and nothing is known of the file.
    fake.mode.store(SERVER_ERROR, Ordering::SeqCst);
    assert_eq!(ask(BROKEN), Err(ThumbRefused::Failed));
    assert_eq!(ask(BROKEN), Err(ThumbRefused::Failed));
    assert_eq!(thumbnail_requests(&fake), 4);
    assert!(!engine.medium_thumbnail_known_absent_for(session, BROKEN));
}
