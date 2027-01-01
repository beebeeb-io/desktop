//! Photos and the thumbnails on the real engine (`EnginePhotos`, `EngineThumbStore`, `EngineThumbs`), against the
//! engine's fake accounts on loopback and a local state of each test's own (`Engine::use_local_state_for_test`):
//! what the library shows, what is asked and when, per item answers, and the session rule: what is shown, asked or
//! answered belongs to the session and the account it was made under. A move to Trash waits at the fake, a
//! thumbnail on its worker, so "while it is on its way" is a state the test is in. Every name and pixel is invented.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use beebeeb_engine::account_binding::Identity;
use beebeeb_engine::app::EngineConfig;
use beebeeb_engine::host::ChannelHost;
use beebeeb_engine::identity::TEST;
use beebeeb_engine::signin::memory_store::MemoryCredentials;
use beebeeb_engine::state_db::{FileEntry, FileStatus, ItemKind, StateDb};
use beebeeb_engine::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use beebeeb_engine::test_api::{FakeApi, Handler, Reply, Request};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::*;
use crate::engine_host::thumbs::EngineThumbs;
use crate::frames::global::grid::ThumbSource;

const PASSWORD: &str = "an invented password for photos";
const WAIT: Duration = Duration::from_secs(30);

const ANSWER: u8 = 0;
const SERVER_ERROR: u8 = 1;

const HARBOUR: &str = "c0000000-0000-4000-8000-000000000801";
const TRAM: &str = "c0000000-0000-4000-8000-000000000802";
const OLD: &str = "c0000000-0000-4000-8000-000000000803";
const SHOT: &str = "c0000000-0000-4000-8000-000000000804";
const BACKUPS: &str = "c0000000-0000-4000-8000-000000000805";
const NOTE: &str = "c0000000-0000-4000-8000-000000000806";
const OTHERS: &str = "c0000000-0000-4000-8000-000000000901";

type Source = EnginePhotos<MemoryCredentials>;
type Store = Arc<EngineThumbStore<MemoryCredentials>>;
type Hold = Arc<Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>>;

struct Fake {
    fake: FakeApi,
    first: Arc<FakeAccount>,
    first_phrase: String,
    second: Arc<FakeAccount>,
    second_phrase: String,
    /// How a move to Trash answers.
    trash_mode: Arc<AtomicU8>,
    /// The next move to Trash or restore says on the first that it reached the fake, then waits on the second.
    hold: Hold,
    /// dm-172: the Large thumbnails are answered 404 while this is set.
    no_large: Arc<std::sync::atomic::AtomicBool>,
    /// dm-186: the Medium thumbnails are answered 404 while this is set.
    no_medium: Arc<std::sync::atomic::AtomicBool>,
}

fn moves(req: &Request) -> bool {
    let route = req.route();
    route.starts_with("DELETE /api/v1/files/")
        || (route.starts_with("POST /api/v1/files/") && route.ends_with("/restore"))
}

fn is_thumbnail(req: &Request) -> bool {
    req.method == "GET" && req.path.contains("/thumbnail/")
}

/// A picture `w` by `h`, all one colour, as a PNG.
fn picture(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&[40, 90, 160, 255].repeat((w * h) as usize))
            .unwrap();
    }
    out
}

fn fake(tag: &str) -> Fake {
    let (first, first_phrase) = FakeAccount::register(&format!("{tag}-one@example.eu"), PASSWORD, TEST_PHRASE);
    let (second, second_phrase) = FakeAccount::register(&format!("{tag}-two@example.eu"), PASSWORD, TEST_PHRASE);
    let (first, second) = (Arc::new(first), Arc::new(second));
    for (id, name) in [
        (HARBOUR, "Invented harbour.jpg"),
        (TRAM, "Invented tram.mov"),
        (OLD, "Invented old.png"),
        (SHOT, "Invented shot.heic"),
    ] {
        first.add_file_with_content(id, None, name, b"not read here");
    }
    second.add_file_with_content(OTHERS, None, "Second account shot.jpg", b"not read here");
    // The stored pictures, per (owner's token, path's end): only the owner's token is answered with one.
    let stored: Vec<(String, String, Vec<u8>)> = vec![
        (
            first.session_token.clone(),
            format!("{HARBOUR}/thumbnail/medium"),
            first.seal_thumbnail(HARBOUR, &picture(40, 20)),
        ),
        (
            first.session_token.clone(),
            format!("{HARBOUR}/thumbnail/large"),
            first.seal_thumbnail(HARBOUR, &picture(80, 40)),
        ),
        (
            second.session_token.clone(),
            format!("{OTHERS}/thumbnail/medium"),
            second.seal_thumbnail(OTHERS, &picture(8, 8)),
        ),
    ];
    let (one, two): (Handler, Handler) = (account_handler(first.clone()), account_handler(second.clone()));
    let (second_email, second_token) = (second.email.clone(), second.session_token.clone());
    let trash_mode = Arc::new(AtomicU8::new(ANSWER));
    let hold = Hold::default();
    let (mode_in, hold_in) = (trash_mode.clone(), hold.clone());
    let no_large = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let no_large_in = no_large.clone();
    let no_medium = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let no_medium_in = no_medium.clone();
    let fake = FakeApi::start(Arc::new(move |req: &Request| {
        let route = req.route();
        if is_thumbnail(req) {
            if req.path.ends_with("/thumbnail/large") && no_large_in.load(Ordering::SeqCst) {
                return Reply::json(404, json!({ "error": "a server body" }));
            }
            if req.path.contains("/thumbnail/medium") && no_medium_in.load(Ordering::SeqCst) {
                return Reply::json(404, json!({ "error": "a server body" }));
            }
            let found = stored
                .iter()
                .find(|(token, path, _)| req.bearer() == Some(token.as_str()) && req.path.ends_with(path.as_str()));
            return match found {
                Some((_, _, blob)) => Reply::bytes(200, blob.clone()),
                None => Reply::json(404, json!({ "error": "a server body" })),
            };
        }
        let theirs = if route.starts_with("POST /api/v1/opaque/") {
            req.json()
                .get("email")
                .and_then(Value::as_str)
                .is_some_and(|sent| sent.eq_ignore_ascii_case(&second_email))
        } else {
            req.bearer() == Some(second_token.as_str())
        };
        let rest = if theirs { &two } else { &one };
        if !moves(req) {
            return rest(req);
        }
        let held = hold_in.lock().unwrap().take();
        if let Some((reached, release)) = held {
            let _ = reached.send(());
            let _ = release.recv_timeout(WAIT);
        }
        if route.starts_with("DELETE ") && mode_in.load(Ordering::SeqCst) == SERVER_ERROR {
            return Reply::json(500, json!({ "error": "a server body" }));
        }
        rest(req)
    }));
    Fake {
        fake,
        first,
        first_phrase,
        second,
        second_phrase,
        trash_mode,
        hold,
        no_large,
        no_medium,
    }
}

static NEXT_SLOT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn engine_at(base: &str) -> Arc<Engine<MemoryCredentials>> {
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        // Its own account directory: the preview store of one test is never another's (dm-156).
        account_id: format!(
            "photos-test-slot-{}",
            NEXT_SLOT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: base.to_string(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the engine opens");
    engine.restore();
    Arc::new(engine)
}

fn sign_in(engine: &Engine<MemoryCredentials>, account: &FakeAccount, phrase: &str) {
    engine
        .sign_in_password(&account.email, Zeroizing::new(PASSWORD.into()))
        .expect("the fake accepts the password");
    engine
        .unlock_with_phrase(Zeroizing::new(phrase.to_string()))
        .expect("the phrase unlocks");
}

/// Noon today, local time, in Unix seconds, less `days` days and `seconds` seconds.
fn noon(days: i64, seconds: i64) -> i64 {
    let noon = Local::now().date_naive().and_hms_opt(12, 0, 0).unwrap();
    Local.from_local_datetime(&noon).single().unwrap().timestamp() - days * 86_400 - seconds
}

fn row(db: &StateDb, id: &str, path: &str, modified: i64, folder: bool) {
    let entry = FileEntry {
        file_id: id.into(),
        path: path.into(),
        status: FileStatus::CloudOnly,
        size_bytes: if folder { 0 } else { 2_000_000 },
        modified_at: modified,
        content_hash: None,
        remote_updated_at: modified,
        parent_id: None,
        item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
    };
    db.upsert_file_with_contract(&entry, |contract| contract.item_kind = entry.item_kind.clone())
        .unwrap();
}

/// A local state recorded as `owner`'s with the first account's library, and the engine reading it. Today: the
/// harbour, the phone's shot, the tram (a video). Ten days ago: one more.
fn local_state(engine: &Engine<MemoryCredentials>, owner: &FakeAccount, more: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    row(&db, HARBOUR, "Trip/Invented harbour.jpg", noon(0, 0), false);
    row(&db, TRAM, "Trip/Invented tram.mov", noon(0, 120), false);
    row(&db, OLD, "Invented old.png", noon(10, 0), false);
    row(&db, NOTE, "Invented note.txt", noon(0, 0), false);
    row(&db, BACKUPS, "Backups", noon(0, 0), true);
    db.mark_backups_root_for_test(BACKUPS).unwrap();
    row(
        &db,
        SHOT,
        "Backups/Invented phone/Camera/Invented shot.heic",
        noon(0, 60),
        false,
    );
    for (id, path) in more {
        row(&db, id, path, noon(20, 0), false);
    }
    db.set_owner(&Identity::new(Some(&owner.user_id), Some(&owner.email)))
        .unwrap();
    drop(db);
    engine.use_local_state_for_test(path);
    dir
}

/// The first account signed in on its own local state, and the Photos source with its store.
fn signed_in(fake: &Fake) -> (Arc<Engine<MemoryCredentials>>, Source, Store, tempfile::TempDir) {
    let engine = engine_at(&fake.fake.base);
    sign_in(&engine, &fake.first, &fake.first_phrase);
    let dir = local_state(&engine, &fake.first, &[]);
    let store = EngineThumbStore::new(engine.clone());
    let source = EnginePhotos::new(engine.clone(), store.clone());
    (engine, source, store, dir)
}

/// Pumps until `done` says so; what was answered on the way.
fn pump_until(source: &mut Source, mut done: impl FnMut(&Source, &[Answered]) -> bool) -> Vec<Answered> {
    let deadline = Instant::now() + WAIT;
    let mut answered = Vec::new();
    loop {
        answered.extend(source.pump().answered);
        if done(source, &answered) {
            return answered;
        }
        assert!(Instant::now() < deadline, "it never came");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The Photos section opens and the library is read.
fn open(source: &mut Source) {
    source.on_screen(true);
    source.opened();
    pump_until(source, |source, _| source.loaded() != Loaded::Loading);
}

/// Pumps until nothing is on its way any more.
fn settle(source: &mut Source) -> Vec<Answered> {
    let mut answered = Vec::new();
    let deadline = Instant::now() + WAIT;
    loop {
        let pumped = source.pump();
        answered.extend(pumped.answered);
        if !pumped.busy {
            return answered;
        }
        assert!(Instant::now() < deadline, "it never settled");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// [`settle`], saying whether any poll on the way asked for a redraw.
fn settle_changed(source: &mut Source) -> bool {
    let deadline = Instant::now() + WAIT;
    let mut changed = false;
    loop {
        let pumped = source.pump();
        changed |= pumped.changed;
        if !pumped.busy {
            return changed;
        }
        assert!(Instant::now() < deadline, "it never settled");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The numbers of what shows, day by day.
fn shown(source: &Source) -> Vec<Vec<PhotoId>> {
    source
        .days(None)
        .iter()
        .enumerate()
        .map(|(day, of)| {
            (0..of.len)
                .map(|index| source.photo(None, day, index).expect("a photo").id)
                .collect()
        })
        .collect()
}

fn hold_next_request(fake: &Fake) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let ((reached, was_reached), (release, released)) = (mpsc::channel(), mpsc::channel());
    *fake.hold.lock().unwrap() = Some((reached, released));
    (was_reached, release)
}

/// Every move to Trash and restore that reached the fake: its route and whose token it carried.
fn sent(fake: &Fake) -> Vec<(String, &'static str)> {
    fake.fake
        .requests()
        .iter()
        .filter(|r| moves(r))
        .map(|r| {
            let whose = match r.bearer() {
                Some(token) if token == fake.first.session_token => "first",
                Some(token) if token == fake.second.session_token => "second",
                _ => "nobody",
            };
            (r.route(), whose)
        })
        .collect()
}

fn thumbnail_requests(fake: &Fake) -> usize {
    fake.fake.requests().iter().filter(|r| is_thumbnail(r)).count()
}

/// Asks for something of the file `id` and waits until its fetch was taken in or dropped.
fn fetch(store: &Store, id: &str, ask: impl FnOnce()) {
    let (release, ended) = store.hold_next_fetch(id);
    ask();
    release.send(()).expect("a worker took the wish");
    ended.recv_timeout(WAIT).expect("the fetch ended");
}

#[test]
fn the_library_shows_the_days_the_devices_and_the_open_photo_of_the_local_state() {
    let fake = fake("library");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    assert!(source.wired() && source.answers_later());

    // Nothing is read from a draw: until the section opens there is no library, and it says so.
    assert_eq!(source.loaded(), Loaded::Loading);
    assert_eq!(source.days(None), []);
    assert_eq!(source.pump().answered, []);
    assert_eq!(source.days(None), [], "a pump reads nothing either");

    open(&mut source);
    assert_eq!(source.loaded(), Loaded::Ready);
    let days = source.days(None);
    assert_eq!(days.len(), 2);
    assert_eq!((days[0].title.as_str(), days[0].len), ("Today", 3));
    assert_eq!(days[1].len, 1);
    assert_eq!(
        days[1].title,
        day_title(local(noon(10, 0)).date_naive(), Local::now().date_naive())
    );

    // Newest first: the harbour, the phone's shot, the tram (a video; online only, so no length).
    let harbour = source.photo(None, 0, 0).unwrap();
    let shot = source.photo(None, 0, 1).unwrap();
    let tram = source.photo(None, 0, 2).unwrap();
    assert_eq!(
        (harbour.kind, harbour.bytes, harbour.uploading),
        (Kind::Photo, 2_000_000, false)
    );
    assert_eq!(tram.kind, Kind::Video(0));
    assert_eq!(source.photo(None, 0, 3), None);
    assert_eq!(source.photo(None, 2, 0), None);

    // The devices are the device folders under Backups that hold a photo.
    let devices = source.devices();
    assert_eq!(devices.len(), 1);
    assert_eq!(
        (
            devices[0].name.as_str(),
            devices[0].kind,
            devices[0].photos,
            devices[0].shown
        ),
        ("Invented phone", DeviceKind::Phone, 1, true)
    );
    assert_eq!(source.days(Some(0)).iter().map(|day| day.len).collect::<Vec<_>>(), [1]);
    assert_eq!(source.photo(Some(0), 0, 0).map(|photo| photo.id), Some(shot.id));
    assert_eq!(source.days(Some(1)), [], "no such device");

    // Totals count what shows; the note and the folders are no photos.
    assert_eq!(
        source.totals(None),
        Totals {
            photos: 3,
            videos: 1,
            bytes: 8_000_000
        }
    );
    assert_eq!(
        source.totals(Some(0)),
        Totals {
            photos: 1,
            videos: 0,
            bytes: 2_000_000
        }
    );
    assert_eq!(
        source.origin(),
        "Photos from Invented phone \u{00B7} 3 from your other folders"
    );
    assert_eq!(source.folders(), []);
    assert_eq!(source.backup_status(), None);

    // The open photo: its own facts, its neighbours in order, its place among what shows.
    let viewing = source.viewing(shot.id).expect("it opens");
    assert_eq!(viewing.name, "Invented shot.heic");
    assert_eq!(viewing.device, "Invented phone");
    assert_eq!(viewing.taken, "Today 11:59");
    assert_eq!(viewing.position, (2, 4));
    assert_eq!(
        viewing
            .strip
            .iter()
            .map(|item| (item.id, item.current))
            .collect::<Vec<_>>(),
        [
            (harbour.id, false),
            (shot.id, true),
            (tram.id, false),
            (shown(&source)[1][0], false)
        ]
    );
    assert_eq!(source.viewing(harbour.id).unwrap().device, "Files");
    assert!(!format!("{viewing:?}").contains("Invented"), "a {{:?}} prints no name");

    let details: Vec<(&str, String)> = source
        .details(shot.id)
        .into_iter()
        .map(|line| (line.label, line.value))
        .collect();
    assert_eq!(details[0], ("Changed", "Today, 11:59".to_string()));
    assert_eq!(details[1], ("From", "Invented phone".to_string()));
    assert_eq!(details[3], ("Where", "Backups / Invented phone / Camera".to_string()));
    assert_eq!(details[4], ("Version history", "1 version".to_string()));
    assert!(!source.kept_offline(shot.id));

    // A hidden device's photos leave what shows; the device still lists them.
    source.set_shown(SourceRef::Device(0), false);
    assert!(source.pump().changed, "the window is told to read the days again");
    assert_eq!(source.days(None)[0].len, 2);
    assert_eq!(source.totals(None).photos, 2);
    assert_eq!(source.days(Some(0))[0].len, 1);
    assert_eq!(source.origin(), "Photos and videos from your folders");
    source.set_shown(SourceRef::Device(0), true);
    assert_eq!(source.days(None)[0].len, 3);
    // A folder is no source here: nothing changes.
    source.set_shown(SourceRef::Folder(0), false);
    assert_eq!(source.days(None)[0].len, 3);
}

#[test]
fn a_day_is_named_by_how_long_ago_it_is() {
    let today = NaiveDate::from_ymd_opt(2026, 11, 14).unwrap();
    let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
    assert_eq!(day_title(today, today), "Today");
    assert_eq!(day_title(day(2026, 11, 13), today), "Yesterday");
    assert_eq!(day_title(day(2026, 11, 9), today), "Monday");
    assert_eq!(day_title(day(2026, 11, 7), today), "7 November");
    assert_eq!(day_title(day(2025, 10, 12), today), "12 October 2025");
}

#[test]
fn a_library_that_could_not_be_read_says_why_and_is_read_again_at_the_next_opening() {
    let fake = fake("unread");
    let engine = engine_at(&fake.fake.base);
    sign_in(&engine, &fake.first, &fake.first_phrase);
    // The local state on this PC is the second account's.
    let _theirs = local_state(&engine, &fake.second, &[]);
    let store = EngineThumbStore::new(engine.clone());
    let mut source = EnginePhotos::new(engine.clone(), store);
    open(&mut source);
    assert_eq!(source.loaded(), Loaded::NotThisAccounts);
    assert_eq!(source.days(None), [], "never another account's library");
    assert_eq!(source.devices(), []);

    // A failed read stamps no freshness: the next opening reads again, at once.
    let _own = local_state(&engine, &fake.first, &[]);
    open(&mut source);
    assert_eq!(source.loaded(), Loaded::Ready);
    assert_eq!(source.days(None)[0].len, 3);

    // A library that is fresh is not read again.
    let _theirs = local_state(&engine, &fake.second, &[]);
    source.opened();
    assert!(!source.pump().busy, "no read was started");
    assert_eq!(source.loaded(), Loaded::Ready);
}

#[test]
fn signed_out_shows_nothing_and_another_account_sees_nothing_of_the_first() {
    let fake = fake("whose");
    let (engine, mut source, store, _dir) = signed_in(&fake);
    open(&mut source);
    let firsts: Vec<PhotoId> = shown(&source).into_iter().flatten().collect();
    assert_eq!(firsts.len(), 4);
    let harbour = firsts[0];
    fetch(&store, HARBOUR, || {
        assert!(source.thumbnail(harbour, Shape::Square).is_none())
    });
    assert!(
        source.thumbnail(harbour, Shape::Square).is_some(),
        "the first account's picture is here"
    );

    // Signed out: every accessor answers nothing at once, before any poll.
    engine.sign_out_keeping_local_data().expect("signed out");
    assert_eq!(source.loaded(), Loaded::SignedOut);
    assert_eq!(source.days(None), []);
    assert_eq!(source.devices(), []);
    assert_eq!(source.totals(None), Totals::default());
    assert_eq!(source.origin(), "");
    assert_eq!(source.viewing(harbour), None);
    assert_eq!(source.details(harbour), []);
    assert!(source.thumbnail(harbour, Shape::Square).is_none());

    // The second account signs in on the same PC (the local state is still the first's).
    sign_in(&engine, &fake.second, &fake.second_phrase);
    assert_eq!(source.days(None), [], "before any poll");
    assert!(
        !EngineThumbs::new(store.clone()).arrived(HARBOUR),
        "the Files grid, by the file's id: the first account's picture is not there for the second"
    );
    assert_eq!(source.viewing(harbour), None);
    assert!(
        source.thumbnail(harbour, Shape::Square).is_none(),
        "the picture went with its session"
    );
    assert_eq!(
        source.trash(&[harbour]),
        Err(Left::Unavailable),
        "a number of the first names nothing"
    );
    assert_eq!(source.restore(&[harbour]), Err(Left::Unavailable));
    source.forget();
    open(&mut source);
    assert_eq!(source.loaded(), Loaded::NotThisAccounts);
    assert_eq!(sent(&fake), [], "nothing was sent for it under any token");
    assert_eq!(
        thumbnail_requests(&fake),
        1,
        "and no picture was asked for under the second session"
    );

    // On its own local state the second account gets its own numbers: none of the first's is handed out again.
    let _own = local_state(&engine, &fake.second, &[]);
    open(&mut source);
    let seconds: Vec<PhotoId> = shown(&source).into_iter().flatten().collect();
    assert_eq!(seconds.len(), 4);
    assert!(seconds.iter().all(|id| !firsts.contains(id)));
}

#[test]
fn a_thumbnail_arrives_in_memory_once_and_a_file_without_one_is_not_asked_again() {
    let fake = fake("thumbs");
    let (_engine, mut source, store, _dir) = signed_in(&fake);
    open(&mut source);
    let ids = shown(&source);
    let (harbour, old) = (ids[0][0], ids[1][0]);
    settle(&mut source);

    // A look only wishes: nothing is fetched on the window's thread.
    let (release, ended) = store.hold_next_fetch(HARBOUR);
    assert!(source.thumbnail(harbour, Shape::Square).is_none());
    assert_eq!(thumbnail_requests(&fake), 0);
    assert!(source.pump().busy, "it is on its way");
    release.send(()).unwrap();
    ended.recv_timeout(WAIT).expect("the fetch ended");
    assert!(source.pump().changed, "the window is told a picture arrived");
    let square = source.thumbnail(harbour, Shape::Square).expect("the picture");
    assert_eq!(square.size(), (20, 20), "the middle of 40 by 20, cut by the engine");
    assert_eq!(thumbnail_requests(&fake), 1);
    assert!(source.thumbnail(harbour, Shape::Square).is_some());
    assert_eq!(thumbnail_requests(&fake), 1, "held: not asked again");

    // The preview is the whole stored picture; win-14: until it is in, the grid's tile shows at once.
    fetch(&store, HARBOUR, || {
        assert!(source.thumbnail(harbour, Shape::Preview).is_some_and(|p| p.size() == (20, 20)))
    });
    // dm-172: the viewer asks for the medium picture too, whole, and shows it until the large one is in.
    draw_until(&mut source, harbour, |_, picture| {
        picture.is_some_and(|p| p.size() == (80, 40))
    });

    // A file with no stored picture stays a plain tile and is not asked again.
    fetch(&store, OLD, || assert!(source.thumbnail(old, Shape::Square).is_none()));
    assert_eq!(thumbnail_requests(&fake), 3);
    assert!(source.thumbnail(old, Shape::Square).is_none());
    assert!(!store.busy(), "no second wish for it");
    assert_eq!(thumbnail_requests(&fake), 3);

    // The Files grid reads the same store, by file id.
    let grid = EngineThumbs::new(store.clone());
    assert!(grid.arrived(HARBOUR));
    assert_eq!(grid.pixels(HARBOUR).map(|p| p.size()), Some((20, 20)));
    assert!(!grid.arrived(OLD) && grid.pixels(OLD).is_none());
    assert_eq!(grid.sample(HARBOUR), None, "only a board fixture names a sample");
    // A video that is online only has no length here, and is never downloaded for one.
    assert_eq!(grid.video_length(TRAM), None);
    settle(&mut source);
    assert_eq!(grid.video_length(TRAM), None);
    assert_eq!(thumbnail_requests(&fake), 3);
}

#[test]
fn a_picture_does_not_stay_for_the_session_of_a_file_that_changes() {
    let fake = fake("stale");
    let (engine, mut source, store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    settle(&mut source);
    fetch(&store, HARBOUR, || {
        assert!(source.thumbnail(harbour, Shape::Square).is_none())
    });
    assert!(source.thumbnail(harbour, Shape::Square).is_some());
    assert_eq!(thumbnail_requests(&fake), 1);

    // Held for long: it is still shown, and read again; the preview store answers (dm-156), so no request.
    store.age_pictures(crate::engine_host::thumbs::REFRESH_AFTER);
    fetch(&store, HARBOUR, || {
        assert!(source.thumbnail(harbour, Shape::Square).is_some(), "shown meanwhile")
    });
    assert_eq!(thumbnail_requests(&fake), 1, "the store answered the refresh");
    assert!(source.thumbnail(harbour, Shape::Square).is_some());
    assert_eq!(thumbnail_requests(&fake), 1, "fresh again: not asked");

    // The file changed (a sync check found a new version): its picture goes at the next read of the library.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    row(&db, HARBOUR, "Trip/Invented harbour.jpg", noon(0, 0) + 30, false);
    row(&db, OLD, "Invented old.png", noon(10, 0), false);
    db.set_owner(&Identity::new(Some(&fake.first.user_id), Some(&fake.first.email)))
        .unwrap();
    drop(db);
    engine.use_local_state_for_test(path);
    source.refresh();
    pump_until(&mut source, |source, _| source.days(None)[0].len == 1);
    assert_eq!(shown(&source)[0], [harbour], "the same file keeps its number");
    let (release, ended) = store.hold_next_fetch(HARBOUR);
    assert!(
        source.thumbnail(harbour, Shape::Square).is_none(),
        "the earlier version's picture is not shown"
    );
    release.send(()).unwrap();
    ended.recv_timeout(WAIT).expect("it is fetched again");
    assert_eq!(thumbnail_requests(&fake), 2, "a new version is not in the store: asked");
}

#[test]
fn a_change_elsewhere_reads_the_library_again_only_once_someone_looked_at_it() {
    let fake = fake("refresh");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    // Never opened: a finished check reads nothing.
    source.refresh();
    assert!(!source.pump().busy);
    assert_eq!(source.days(None), []);
    // Opened and fresh: a finished check reads again all the same.
    open(&mut source);
    settle(&mut source);
    source.refresh();
    assert!(source.pump().busy, "a read is on its way");
    settle(&mut source);
    assert_eq!(source.days(None)[0].len, 3);
}

/// A redraw of the whole window is dear: a library that says what is shown already asks for none.
#[test]
fn a_library_that_is_the_same_asks_no_redraw_and_a_changed_one_does() {
    let fake = fake("same");
    let (engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    settle(&mut source);
    let before = shown(&source);

    source.refresh();
    assert!(!settle_changed(&mut source), "the same photos");
    assert_eq!(shown(&source), before);

    // One photo's row changed: the same days, another photo to draw.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    row(&db, HARBOUR, "Trip/Invented harbour.jpg", noon(0, 0) + 30, false);
    row(&db, OLD, "Invented old.png", noon(10, 0), false);
    db.set_owner(&Identity::new(Some(&fake.first.user_id), Some(&fake.first.email)))
        .unwrap();
    drop(db);
    engine.use_local_state_for_test(path);
    source.refresh();
    assert!(settle_changed(&mut source));
    assert_eq!(source.days(None)[0].len, 1);
}

/// The days' titles are words of a date: the same photos on a later day are drawn anew.
#[test]
fn the_same_library_on_another_date_and_a_line_that_moved_ask_for_a_redraw() {
    let fake = fake("same-later");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    settle(&mut source);

    let library = source.library.as_mut().expect("a library");
    library.day = library.day.pred_opt().expect("a day before");
    source.refresh();
    assert!(settle_changed(&mut source));

    // The window drew another folder list than the one held now (a read landed since).
    let held = source.folders();
    source.lines.lock().unwrap().folders = Some(vec![Folder {
        name: "Invented".into(),
        detail: String::new(),
        shown: true,
    }]);
    source.on_screen(false);
    assert!(!source.pump().changed, "Photos is not on screen");
    source.on_screen(true);
    assert!(source.pump().changed);
    assert_eq!(source.folders(), held);
}

/// A folder change the engine refuses reads the same library again; the window is still told.
#[test]
fn a_folder_change_asks_for_a_redraw_also_when_the_photos_are_the_same() {
    let fake = fake("same-folder");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    settle(&mut source);
    // The dialog is open: a refusal is told under the session and account the list was asked for.
    let _ = source.folders();
    assert!(source.add_folder(HARBOUR), "asked");
    assert!(settle_changed(&mut source));
    assert!(source.folder_refused(), "a file is no folder");
}

#[test]
fn a_thumbnail_wished_under_one_account_is_never_fetched_or_kept_under_another() {
    let fake = fake("thumb-whose");
    let (engine, mut source, store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];

    // The wish waits on its worker; meanwhile the second account signs in.
    let (release, ended) = store.hold_next_fetch(HARBOUR);
    assert!(source.thumbnail(harbour, Shape::Square).is_none());
    engine.sign_out_keeping_local_data().expect("signed out");
    sign_in(&engine, &fake.second, &fake.second_phrase);
    release.send(()).unwrap();
    ended.recv_timeout(WAIT).expect("the fetch ended");
    assert_eq!(thumbnail_requests(&fake), 0, "nothing was asked under any token");

    // The second account, by the first's file id: nothing of the first, and the server's refusal keeps nothing.
    let grid = EngineThumbs::new(store.clone());
    let _own = local_state(&engine, &fake.second, &[(HARBOUR, "Other/Invented harbour.jpg")]);
    fetch(&store, HARBOUR, || assert!(!grid.arrived(HARBOUR)));
    assert!(!grid.arrived(HARBOUR));
    assert!(grid.pixels(HARBOUR).is_none());
    // What was asked for it carried the second account's token, and Beebeeb answered that with no picture.
    let asked: Vec<bool> = fake
        .fake
        .requests()
        .iter()
        .filter(|r| is_thumbnail(r))
        .map(|r| r.bearer() == Some(fake.second.session_token.as_str()))
        .collect();
    assert_eq!(asked, [true]);
}

#[test]
fn a_move_to_trash_is_shown_only_once_beebeeb_answered_and_undo_puts_it_back() {
    let fake = fake("trash");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let ids = shown(&source);
    let (harbour, shot, tram) = (ids[0][0], ids[0][1], ids[0][2]);

    let (reached, release) = hold_next_request(&fake);
    assert_eq!(source.trash(&[harbour, tram]), Ok(()), "accepted");
    reached.recv_timeout(WAIT).expect("the first reached Beebeeb");
    // Asked, not answered: nothing left the library, and nothing is said.
    assert_eq!(source.pump().answered, []);
    assert_eq!(shown(&source)[0], [harbour, shot, tram]);
    // A second press on one of them sends nothing and says so.
    assert_eq!(source.trash(&[harbour]), Err(Left::InFlight));
    release.send(()).unwrap();

    let answered = pump_until(&mut source, |_, answered| !answered.is_empty());
    assert_eq!(answered, [Answered::Trashed(vec![(harbour, None), (tram, None)])]);
    assert_eq!(
        sent(&fake),
        [
            (format!("DELETE /api/v1/files/{HARBOUR}"), "first"),
            (format!("DELETE /api/v1/files/{TRAM}"), "first")
        ]
    );
    assert_eq!(shown(&source)[0], [shot], "they left the library");
    assert_eq!(source.viewing(harbour), None);
    assert!(!fake.first.trash_item(HARBOUR), "Beebeeb has it in Trash already");
    // The read after the answer still finds them in the local state (it follows later): they stay out.
    assert_eq!(settle(&mut source), []);
    assert_eq!(shown(&source)[0], [shot]);

    // Undo: under the session of the move; they stand in the library again, with the numbers they had.
    assert_eq!(source.restore(&[harbour, tram]), Ok(()));
    let answered = pump_until(&mut source, |_, answered| !answered.is_empty());
    assert_eq!(answered, [Answered::Restored(vec![(harbour, None), (tram, None)])]);
    assert_eq!(shown(&source)[0], [harbour, shot, tram]);
    assert!(fake.first.trash_item(HARBOUR), "Beebeeb put it back");
    assert_eq!(settle(&mut source), []);
    assert_eq!(shown(&source)[0], [harbour, shot, tram]);

    // Put back: no longer what Undo is for.
    assert_eq!(source.restore(&[tram]), Err(Left::Unavailable));
    assert_eq!(sent(&fake).len(), 4, "a refused Undo sends nothing");
}

#[test]
fn what_beebeeb_refuses_is_said_per_item_and_another_accounts_photo_changes_nothing() {
    let fake = fake("refused");
    let engine = engine_at(&fake.fake.base);
    sign_in(&engine, &fake.first, &fake.first_phrase);
    // The local state lists a file that is the second account's at Beebeeb.
    let _dir = local_state(&engine, &fake.first, &[(OTHERS, "Other/Second account shot.jpg")]);
    let mut source = EnginePhotos::new(engine.clone(), EngineThumbStore::new(engine.clone()));
    open(&mut source);
    let ids = shown(&source);
    let (harbour, others) = (ids[0][0], ids[2][0]);

    // Another account's photo, by its id: as if it were not there. It stays, here and at Beebeeb.
    assert_eq!(source.trash(&[others]), Ok(()));
    let answered = pump_until(&mut source, |_, answered| !answered.is_empty());
    assert_eq!(answered, [Answered::Trashed(vec![(others, Some(Left::Failed))])]);
    assert_eq!(settle(&mut source), []);
    assert_eq!(shown(&source)[2], [others], "nothing left the library");
    assert!(
        fake.second.trash_item(OTHERS),
        "the second account's file was not in Trash"
    );
    fake.second.restore_item(OTHERS);
    assert_eq!(
        source.restore(&[others]),
        Err(Left::Unavailable),
        "and there is nothing to undo"
    );

    // A refusal of the server: said for that item, which stays; Try again works once it answers.
    fake.trash_mode.store(SERVER_ERROR, Ordering::SeqCst);
    assert_eq!(source.trash(&[harbour]), Ok(()));
    let answered = pump_until(&mut source, |_, answered| !answered.is_empty());
    assert_eq!(answered, [Answered::Trashed(vec![(harbour, Some(Left::Failed))])]);
    assert_eq!(shown(&source)[0][0], harbour);
    fake.trash_mode.store(ANSWER, Ordering::SeqCst);
    assert_eq!(source.trash(&[harbour]), Ok(()), "the mark of the failed one is gone");
    let answered = pump_until(&mut source, |_, answered| !answered.is_empty());
    assert_eq!(answered, [Answered::Trashed(vec![(harbour, None)])]);
}

#[test]
fn an_answer_that_lands_under_another_account_is_dropped() {
    let fake = fake("late");
    let (engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];

    // The move is at Beebeeb, sent under the first account's session, when the second account signs in.
    let (reached, release) = hold_next_request(&fake);
    assert_eq!(source.trash(&[harbour]), Ok(()));
    reached.recv_timeout(WAIT).expect("it reached Beebeeb");
    engine.sign_out_keeping_local_data().expect("signed out");
    sign_in(&engine, &fake.second, &fake.second_phrase);
    release.send(()).unwrap();
    // Whatever the worker answers, nothing of it is handed to the window of the second account. (Looked at for a
    // while: an answer handed over would be there within it.)
    let until = Instant::now() + Duration::from_millis(400);
    while Instant::now() < until {
        assert_eq!(source.pump().answered, []);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(source.days(None), []);
    assert_eq!(
        source.restore(&[harbour]),
        Err(Left::Unavailable),
        "nothing is held for Undo"
    );
    assert_eq!(sent(&fake), [(format!("DELETE /api/v1/files/{HARBOUR}"), "first")]);
}

#[test]
fn keep_on_this_pc_is_said_only_once_this_pc_answered() {
    let fake = fake("keep");
    let (engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];

    // This PC keeps it: said once answered, and the library says it is kept.
    source.keep_says = Some(Ok(()));
    assert_eq!(source.keep_offline(harbour, true), Ok(()));
    assert!(!source.kept_offline(harbour), "not before the answer");
    let answered = pump_until(&mut source, |_, answered| !answered.is_empty());
    assert_eq!(
        answered,
        [Answered::Kept {
            id: harbour,
            keep: true,
            left: None
        }]
    );
    assert!(source.kept_offline(harbour));
    settle(&mut source);

    // The engine itself, with no sync folder set on this PC: refused, said, and nothing is drawn as kept.
    let tram = shown(&source)[0][2];
    assert_eq!(source.keep_offline(tram, true), Ok(()));
    let answered = pump_until(&mut source, |_, answered| !answered.is_empty());
    assert_eq!(
        answered,
        [Answered::Kept {
            id: tram,
            keep: true,
            left: Some(Left::Failed)
        }]
    );
    assert!(!source.kept_offline(tram));
    settle(&mut source);

    // The engine's own rule, with the engine's parts: Keep for a session that is no longer the one in memory is
    // refused as not signed in, before anything of this PC is read; for the session that is here it gets as far
    // as this PC's settings (no sync folder is set in a test).
    let earlier = engine.session_turn();
    engine.sign_out_keeping_local_data().expect("signed out");
    sign_in(&engine, &fake.first, &fake.first_phrase);
    assert_eq!(
        engine.set_kept_for(earlier, HARBOUR, true).err().as_deref(),
        Some("not signed in")
    );
    let here = engine.set_kept_for(engine.session_turn(), HARBOUR, true);
    assert!(here.as_ref().is_err_and(|why| why != "not signed in"), "{here:?}");
    source.forget();
    open(&mut source);
    let tram = shown(&source)[0][2];

    // An answer for a session that is gone is dropped.
    source.keep_says = Some(Ok(()));
    assert_eq!(source.keep_offline(tram, true), Ok(()));
    engine.lock();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(settle(&mut source), []);
    assert_eq!(
        source.keep_offline(tram, true),
        Err(Left::Unavailable),
        "locked: nothing is asked"
    );
}

// Media (M8): a video in Photos plays in the shell's player. Declared here so it shares this file's fixtures.
#[path = "photos_video_tests.rs"]
mod video;

#[test]
fn undo_after_read_mid_batch_restores_every_photo_offered() {
    let fake = fake("undo-mid-batch");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let ids = shown(&source);
    let (harbour, tram) = (ids[0][0], ids[0][2]);

    let (reached, release) = hold_next_request(&fake);
    assert_eq!(source.trash(&[harbour, tram]), Ok(()), "accepted");
    reached.recv_timeout(WAIT).expect("the first reached Beebeeb");
    // A library read in the middle of the batch no longer lists one of the two (it is only in the numbers).
    let library = source.library.as_mut().expect("a library");
    let at = library
        .photos
        .iter()
        .position(|photo| photo.id == TRAM)
        .expect("tram is listed");
    library.photos.remove(at);
    library.ids.remove(at);
    release.send(()).unwrap();

    let answered = pump_until(&mut source, |_, answered| !answered.is_empty());
    assert_eq!(answered, [Answered::Trashed(vec![(harbour, None), (tram, None)])]);
    // Undo names what the press offered: both are put back, the one the read dropped included.
    assert_eq!(
        source.restore(&[harbour, tram]),
        Ok(()),
        "Undo is not refused for a photo rows() could not map"
    );
    let answered = pump_until(&mut source, |_, answered| !answered.is_empty());
    assert_eq!(answered, [Answered::Restored(vec![(harbour, None), (tram, None)])]);
    assert!(
        fake.first.trash_item(TRAM) && fake.first.trash_item(HARBOUR),
        "Beebeeb put both back"
    );
}

#[test]
fn keep_several_is_one_job_and_one_message_with_a_count() {
    let fake = fake("keep-several");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let three = shown(&source)[0][..3].to_vec();

    // A selection of three: every press is accepted and ONE worker takes the three, in the order pressed.
    for id in &three {
        assert_eq!(source.keep_offline(*id, true), Ok(()));
    }
    assert_eq!(source.keep_workers, 1, "one worker, not one thread per photo");
    // The engine here has no sync folder set: each is left, and each is said, in order, for the window to count.
    let mut said = Vec::new();
    while said.len() < three.len() {
        said.extend(pump_until(&mut source, |_, answered| !answered.is_empty()));
    }
    let wanted: Vec<Answered> = three
        .iter()
        .map(|id| Answered::Kept {
            id: *id,
            keep: true,
            left: Some(Left::Failed),
        })
        .collect();
    assert_eq!(said, wanted);
    assert_eq!(source.keep_workers, 1, "still the one worker");
    // The window turns those three answers into ONE message with the count: the session test
    // `keep_several_failures_are_one_message_with_the_count`.
}

/// Pumps until `done` says so of what the original's download answered.
fn originals_until(source: &mut Source, mut done: impl FnMut(&[OriginalAnswer]) -> bool) -> Vec<OriginalAnswer> {
    let deadline = Instant::now() + WAIT;
    let mut got = Vec::new();
    loop {
        got.extend(source.pump().originals);
        if done(&got) {
            return got;
        }
        assert!(Instant::now() < deadline, "it never came");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn png() -> Vec<u8> {
    include_bytes!("../frames/photos/assets/photo-1-preview.png").to_vec()
}

#[test]
fn the_original_reports_its_progress_then_swaps_the_picture_in_and_stop_keeps_nothing_of_it() {
    let fake = fake("original");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    assert!(source.original(harbour).is_none());

    // Progress moves, the picture is only there once decoded.
    let (go_on_tx, go_on_rx) = mpsc::channel::<()>();
    source.fetch_says = Some(Box::new(move |progress, _cancel| {
        progress(1_000, 4_000);
        let _ = go_on_rx.recv();
        progress(4_000, 4_000);
        Ok(png())
    }));
    assert!(source.download_original(harbour));
    let answered = originals_until(&mut source, |answered| {
        answered.iter().any(|a| {
            matches!(
                a,
                OriginalAnswer::Progress {
                    done: 1_000,
                    total: 4_000,
                    ..
                }
            )
        })
    });
    assert!(answered.iter().all(|a| !matches!(a, OriginalAnswer::Done(_))));
    assert!(source.original(harbour).is_none(), "nothing before the end");
    go_on_tx.send(()).unwrap();
    let answered = originals_until(&mut source, |answered| {
        answered.contains(&OriginalAnswer::Done(harbour))
    });
    assert!(answered.contains(&OriginalAnswer::Done(harbour)));
    assert!(source.original(harbour).is_some());

    // Stop: the preview stays, nothing of the original is held.
    source.stop_original(harbour);
    assert!(source.original(harbour).is_none());

    // Stopped while it downloads: its later answers are dropped and nothing arrives.
    let (go_on_tx, go_on_rx) = mpsc::channel::<()>();
    source.fetch_says = Some(Box::new(move |progress, cancel| {
        progress(500, 4_000);
        let _ = go_on_rx.recv();
        if cancel.load(Ordering::SeqCst) {
            return Err(());
        }
        Ok(png())
    }));
    assert!(source.download_original(harbour));
    source.stop_original(harbour);
    go_on_tx.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let late = source.pump();
    assert!(late.answered.is_empty(), "{:?}", late.answered);
    assert_eq!(late.originals, [], "nothing of a stopped download arrives");
    assert!(source.original(harbour).is_none());

    // Bytes that came and are not a picture: said as cannot be shown (not as a failed download), nothing held.
    source.fetch_says = Some(Box::new(|_, _| Ok(b"not a picture".to_vec())));
    assert!(source.download_original(harbour));
    let answered = originals_until(&mut source, |answered| !answered.is_empty());
    assert_eq!(answered, [OriginalAnswer::CannotShow(harbour)]);
    assert!(source.original(harbour).is_none());
}

/// w31 (the Windows test machine, 2026-11-20): the Original tab of a HEIC or a RAW downloaded the whole file and then refused it
/// (the decoder here opens PNG, JPEG, GIF and WebP only). Such a format is refused by its name, before any download,
/// with words to say; the formats that open are asked for as before.
#[test]
fn w31_an_original_no_decoder_here_opens_is_refused_by_name_before_any_download() {
    // A Mac opens a HEIC itself (see the test below); a RAW and every HEIC elsewhere go by the helper.
    let refused: &[&str] = if cfg!(target_os = "macos") {
        &["c.dng", "d.cr2", "e.arw"]
    } else {
        &["IMG_0001.HEIC", "a.heic", "b.heif", "c.dng", "d.cr2", "e.arw"]
    };
    for name in refused {
        assert!(original_refused_for(name).is_some(), "{name}");
    }
    #[cfg(not(target_os = "macos"))]
    assert!(original_refused_for("a.heic").unwrap().starts_with("HEIC photos can"));
    for name in ["a.jpg", "b.JPEG", "c.png", "d.gif", "e.webp"] {
        assert_eq!(original_refused_for(name), None, "{name}");
    }
}

/// 2026-12-14 (the owner's Mac): the Original tab of an iPhone HEIC said "HEIC photos can't be shown at full size on
/// this Mac yet": the name check asked the media helper, which has no HEIC decoder on a Mac. A Mac decodes it with
/// ImageIO in the Office service, as for thumbnails.
#[cfg(target_os = "macos")]
#[test]
fn a_heic_original_is_not_refused_on_a_mac() {
    for name in ["IMG_0001.HEIC", "a.heic", "b.heif"] {
        assert_eq!(original_refused_for(name), None, "{name}");
    }
}

/// The real HEIC fixture (64 x 32, left half red, right half blue) through `decode`, the path the Original tab
/// takes, in the real Office service helper (found beside the test binary, or at `BB_OFFICE_HELPER`).
/// Ignored in a plain run: outside a bundle the helper's deny-default profile denies macOS's HEVC decoder and it
/// answers `Damaged` (measured, `beebeeb-office-render/tests/sandbox_macos.rs`; `decode_at` then says `None`, the
/// same as the Office service not being there). Run it with `--ignored` where the helper is the app's XPC service.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "HEVC decodes only in the app's XPC service, not under a plain test sandbox"]
fn a_real_heic_original_decodes_to_its_pixels_on_a_mac() {
    const PHOTO: &[u8] = include_bytes!("../../../beebeeb-office-render/tests/fixtures/photo-64x32.heic");
    if crate::engine_host::office_host::helper_exe().is_none() {
        let from = std::env::var_os("BB_OFFICE_HELPER").expect("no Office helper beside the test binary: set BB_OFFICE_HELPER");
        let beside = std::env::current_exe().unwrap().with_file_name(crate::engine_host::office_host::HELPER_EXE);
        std::fs::copy(from, beside).unwrap();
    }
    let pixels = decode(PHOTO).expect("a Mac decodes a HEIC");
    assert_eq!(pixels.size(), (64, 32));
}

// ---------------------------------------------------------------------------
// dm-159: the viewer's stored preview, and the upgrade of a lower one
// ---------------------------------------------------------------------------

use crate::engine_host::preview_upgrade::{PreviewUpgrades, UpgradeFrom, UpgradeState};
use beebeeb_engine::photo_previews::{PreviewFormat, PreviewSetting};

/// Upgrades that record what they were asked and answer the state a test sets.
#[derive(Default)]
struct Upgrades {
    starts: Mutex<Vec<(String, UpgradeFrom, u32)>>,
    state: Mutex<Option<UpgradeState>>,
}

impl PreviewUpgrades for Upgrades {
    fn start(&self, file_id: &str, setting: PreviewSetting, from: UpgradeFrom) -> bool {
        self.starts
            .lock()
            .unwrap()
            .push((file_id.to_string(), from, setting.px));
        true
    }
    fn state(&self, _file_id: &str) -> UpgradeState {
        (*self.state.lock().unwrap()).unwrap_or(UpgradeState::Running { done: 1, total: 2 })
    }
}

fn pixels_of(width: u32, height: u32) -> Pixels {
    let pixels = Pixels::new();
    pixels.set(width, height, vec![200; (width * height * 4) as usize]);
    pixels
}

fn setting(px: u32) -> PreviewSetting {
    PreviewSetting {
        enabled: true,
        format: PreviewFormat::Heic,
        px,
    }
}

fn looked(verdict: Verdict, stored: Option<(u32, &str)>, px: u32) -> Looked {
    Looked {
        verdict,
        stored: stored.map(|(side, words)| (pixels_of(side, side), words.to_string())),
        setting: Some(setting(px)),
        failed: false,
    }
}

/// Opens the first photo as the viewer does (it draws the preview) and pumps until its look is answered.
fn view_with(source: &mut Source, says: Looked, id: PhotoId) {
    *source.look_says.lock().unwrap() = Some(says);
    // The large thumbnail first: the draw only asks.
    let _ = source.thumbnail(id, Shape::Preview);
    let deadline = Instant::now() + WAIT;
    while source
        .preview
        .lock()
        .unwrap()
        .as_ref()
        .is_none_or(|view| view.loading.is_some())
    {
        source.pump();
        assert!(Instant::now() < deadline, "the look never answered");
        std::thread::sleep(Duration::from_millis(5));
    }
    source.pump();
}

#[test]
fn dm_159_the_chip_says_the_stored_previews_real_size_and_format_and_the_picture_is_its() {
    let fake = fake("preview-chip");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    view_with(&mut source, looked(Verdict::Fine, Some((6, "4K HEIC")), 3840), harbour);
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "4K HEIC");
    assert_eq!(
        source.thumbnail(harbour, Shape::Preview).map(|p| p.size()),
        Some((6, 6)),
        "the stored preview is the picture"
    );
    assert_eq!(source.older_preview(harbour), None, "current: nothing is said");
}

#[test]
fn dm_159_a_lower_preview_of_an_own_photo_here_is_upgraded_once_by_itself_and_done_swaps_the_picture() {
    let fake = fake("preview-local");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    let upgrades = Arc::new(Upgrades::default());
    source.upgrades = upgrades.clone();
    view_with(
        &mut source,
        looked(Verdict::Lower { local: true }, Some((4, "2K JPEG")), 3840),
        harbour,
    );
    assert_eq!(
        upgrades.starts.lock().unwrap().as_slice(),
        [(HARBOUR.to_string(), UpgradeFrom::LocalCopy, 3840)]
    );
    assert_eq!(source.older_preview(harbour), Some(OlderPreview::Making));
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "2K JPEG");
    for _ in 0..5 {
        source.pump();
    }
    assert_eq!(
        upgrades.starts.lock().unwrap().len(),
        1,
        "one upgrade, not one per pump"
    );
    assert!(!source.make_preview(harbour), "no second one by a press");

    // Done: the old picture stays until the new one is decoded, then it is replaced.
    *source.look_says.lock().unwrap() = Some(looked(Verdict::Fine, Some((8, "4K JPEG")), 3840));
    *upgrades.state.lock().unwrap() = Some(UpgradeState::Done);
    assert_eq!(
        source.thumbnail(harbour, Shape::Preview).map(|p| p.size()),
        Some((4, 4))
    );
    let deadline = Instant::now() + WAIT;
    while source.viewing(harbour).unwrap().preview_format != "4K JPEG" {
        source.pump();
        assert!(Instant::now() < deadline, "the new preview never came");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        source.thumbnail(harbour, Shape::Preview).map(|p| p.size()),
        Some((8, 8))
    );
    assert_eq!(source.older_preview(harbour), None);
    assert_eq!(upgrades.starts.lock().unwrap().len(), 1);
}

#[test]
fn dm_159_a_lower_preview_of_an_online_only_photo_offers_make_in_the_settings_size_and_starts_with_a_download() {
    for (px, size) in [(2560, "2K"), (3840, "4K")] {
        let fake = fake("preview-online");
        let (_engine, mut source, _store, _dir) = signed_in(&fake);
        open(&mut source);
        let harbour = shown(&source)[0][0];
        let upgrades = Arc::new(Upgrades::default());
        source.upgrades = upgrades.clone();
        view_with(
            &mut source,
            looked(Verdict::Lower { local: false }, Some((4, "2K JPEG")), px),
            harbour,
        );
        assert_eq!(source.older_preview(harbour), Some(OlderPreview::Make { size }));
        assert!(
            upgrades.starts.lock().unwrap().is_empty(),
            "nothing starts before the press"
        );
        assert!(source.make_preview(harbour));
        assert_eq!(
            upgrades.starts.lock().unwrap().as_slice(),
            [(HARBOUR.to_string(), UpgradeFrom::Download, px)]
        );
        assert_eq!(source.older_preview(harbour), Some(OlderPreview::Making));
    }
}

#[test]
fn dm_159_another_persons_photo_shows_the_notice_only() {
    let fake = fake("preview-other");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    let upgrades = Arc::new(Upgrades::default());
    source.upgrades = upgrades.clone();
    view_with(&mut source, looked(Verdict::Another, None, 3840), harbour);
    assert_eq!(source.older_preview(harbour), Some(OlderPreview::Notice));
    assert!(!source.make_preview(harbour));
    assert!(upgrades.starts.lock().unwrap().is_empty());
}

#[test]
fn dm_159_sizes_and_verdicts() {
    assert_eq!([3840, 2560, 1920, 1280].map(px_label), ["4K", "2K", "1080p", "720p"]);
    let state = |has_preview, px| PreviewState {
        id: "x".into(),
        has_preview,
        format: has_preview.then_some(PreviewFormat::Jpeg),
        px,
        bytes: None,
        updated_at: None,
        size: None,
    };
    let at4k = setting(3840);
    // 0…8 as v8 (foreign: shared by another), an owner id otherwise.
    let foreign = "c0000000-0000-8000-8000-000000000801";
    assert!(!is_own(foreign) && is_own(HARBOUR));
    assert_eq!(verdict_of(None, at4k, true, false), Verdict::Another);
    assert_eq!(
        verdict_of(None, at4k, true, true),
        Verdict::Unknown,
        "an own file the list lacks says nothing"
    );
    assert_eq!(
        verdict_of(Some(&state(true, Some(3840))), at4k, true, true),
        Verdict::Fine
    );
    assert_eq!(
        verdict_of(Some(&state(true, Some(2560))), at4k, false, true),
        Verdict::Lower { local: false }
    );
    assert_eq!(
        verdict_of(Some(&state(false, None)), at4k, true, true),
        Verdict::Lower { local: true }
    );
}

/// Draws the viewer's picture until `done` says so (pumping, as the window does).
fn draw_until(source: &mut Source, id: PhotoId, mut done: impl FnMut(&Source, Option<Pixels>) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        source.pump();
        let picture = source.thumbnail(id, Shape::Preview);
        if done(source, picture) {
            return;
        }
        assert!(Instant::now() < deadline, "it never came");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn dm_172_no_large_and_no_stored_preview_shows_the_medium_picture_whole_and_says_thumbnail() {
    let fake = fake("viewer-never-blank");
    fake.no_large.store(true, Ordering::SeqCst);
    let (_engine, mut source, store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    *source.look_says.lock().unwrap() = Some(looked(Verdict::Fine, None, 3840));
    assert_eq!(
        source.viewing(harbour).unwrap().preview_format,
        "Loading preview",
        "nothing is in yet"
    );
    // The first draw after the medium picture is in shows it, at its own proportions (40 by 20, not a square).
    let mut size = None;
    draw_until(&mut source, harbour, |source, picture| {
        size = picture.map(|p| p.size());
        size.is_some()
            && !source.thumbs.busy()
            && source
                .preview
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|v| v.loading.is_none())
    });
    assert_eq!(size, Some((40, 20)));
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "Thumbnail");
    {
        let hold = source.preview.lock().unwrap();
        let view = hold.as_ref().unwrap();
        assert_eq!(
            (view.first, view.last, view.logged),
            (Some(Shown::Medium), Some(Shown::Medium), true)
        );
    }

    // The large one is refused until it is asked again: a reopen is not blank, and still says "Thumbnail".
    source.preview.lock().unwrap().as_mut().unwrap().last_seen -= Duration::from_secs(5);
    assert_eq!(
        source.thumbnail(harbour, Shape::Preview).map(|p| p.size()),
        Some((40, 20))
    );
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "Thumbnail");

    // The large one comes later and replaces it.
    fake.no_large.store(false, Ordering::SeqCst);
    store.drop_file(HARBOUR);
    let mut size = None;
    // As above, the chip is read once the load has settled: the picture can be drawn a moment before it is (win-30:
    // 1 in 9 Windows runs read "Loading preview" here).
    draw_until(&mut source, harbour, |source, picture| {
        size = picture.map(|p| p.size());
        size == Some((80, 40))
            && !source.thumbs.busy()
            && source
                .preview
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|v| v.loading.is_none())
    });
    assert_eq!(
        source.viewing(harbour).unwrap().preview_format,
        "",
        "the large thumbnail alone: the chip's \"Preview\""
    );
}

#[test]
fn dm_172_a_refused_look_is_asked_again_at_the_next_open_not_never() {
    let fake = fake("viewer-look-again");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    let mut refused = looked(Verdict::Unknown, None, 3840);
    refused.failed = true;
    view_with(&mut source, refused, harbour);
    assert!(source.preview.lock().unwrap().as_ref().unwrap().failed);
    // Drawn again at once (the answer's own redraw): not asked again.
    let _ = source.thumbnail(harbour, Shape::Preview);
    assert!(source.preview.lock().unwrap().as_ref().unwrap().loading.is_none());
    // Opened again after a while: asked again, and the stored preview is shown when it comes.
    *source.look_says.lock().unwrap() = Some(looked(Verdict::Fine, Some((6, "4K HEIC")), 3840));
    source.preview.lock().unwrap().as_mut().unwrap().last_seen -= Duration::from_secs(5);
    let _ = source.thumbnail(harbour, Shape::Preview);
    assert!(
        source.preview.lock().unwrap().as_ref().unwrap().loading.is_some(),
        "asked again"
    );
    draw_until(&mut source, harbour, |_, picture| {
        picture.is_some_and(|p| p.size() == (6, 6))
    });
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "4K HEIC");
}

#[test]
fn dm_186_previews_off_judges_nothing() {
    let off = PreviewSetting {
        enabled: false,
        ..setting(3840)
    };
    let state = PreviewState {
        id: "x".into(),
        has_preview: false,
        format: None,
        px: None,
        bytes: None,
        updated_at: None,
        size: None,
    };
    assert_eq!(verdict_of(Some(&state), off, true, true), Verdict::Unknown);
    assert_eq!(verdict_of(None, off, true, false), Verdict::Unknown, "no notice either");
}

#[test]
fn dm_186_previews_off_starts_no_remake_and_offers_no_make() {
    let off = PreviewSetting {
        enabled: false,
        ..setting(3840)
    };
    let fake = fake("previews-off");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    let upgrades = Arc::new(Upgrades::default());
    source.upgrades = upgrades.clone();
    // Even a look that (wrongly) calls the photo lower with a local original starts nothing while the setting is off.
    let mut says = looked(Verdict::Lower { local: true }, Some((4, "2K JPEG")), 3840);
    says.setting = Some(off);
    view_with(&mut source, says, harbour);
    assert!(upgrades.starts.lock().unwrap().is_empty(), "no remake by itself");
    // An online-only lower verdict: a press is refused.
    source.preview.lock().unwrap().as_mut().unwrap().verdict = Verdict::Lower { local: false };
    assert!(!source.make_preview(harbour));
    assert!(upgrades.starts.lock().unwrap().is_empty());
}

#[test]
fn dm_186_no_source_at_all_says_no_preview_once_the_lookups_end() {
    let fake = fake("no-preview");
    fake.no_large.store(true, Ordering::SeqCst);
    fake.no_medium.store(true, Ordering::SeqCst);
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    *source.look_says.lock().unwrap() = Some(looked(Verdict::Fine, None, 3840));
    assert_eq!(
        source.viewing(harbour).unwrap().preview_format,
        "Loading preview",
        "nothing is in yet"
    );
    draw_until(&mut source, harbour, |source, _| {
        !source.thumbs.busy()
            && source
                .preview
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|v| v.loading.is_none())
    });
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "No preview");
}

#[test]
fn dm_225_other_photos_in_the_queue_do_not_keep_the_chip_on_loading() {
    let fake = fake("chip-per-photo");
    fake.no_large.store(true, Ordering::SeqCst);
    fake.no_medium.store(true, Ordering::SeqCst);
    let (_engine, mut source, store, _dir) = signed_in(&fake);
    open(&mut source);
    let ids = shown(&source);
    let (harbour, old) = (ids[0][0], ids[1][0]);
    *source.look_says.lock().unwrap() = Some(looked(Verdict::Fine, None, 3840));
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "Loading preview");
    draw_until(&mut source, harbour, |source, _| {
        !source.thumbs.busy()
            && source
                .preview
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|v| v.loading.is_none())
    });
    // Another photo's tile is on its way (held on its worker): the queue is busy, this photo's asks are not.
    let (release, ended) = store.hold_next_fetch(OLD);
    assert!(source.thumbnail(old, Shape::Square).is_none());
    assert!(store.busy(), "the queue is busy for another photo");
    assert!(!store.busy_for(HARBOUR));
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "No preview");
    release.send(()).unwrap();
    ended.recv_timeout(WAIT).expect("the fetch ended");
}

#[test]
fn dm_225_this_photos_own_ask_in_flight_says_loading_preview() {
    let fake = fake("chip-own-ask");
    let (_engine, mut source, store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    *source.look_says.lock().unwrap() = Some(looked(Verdict::Fine, None, 3840));
    let (release, ended) = store.hold_next_fetch(HARBOUR);
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "Loading preview");
    assert!(store.busy_for(HARBOUR), "its own ask is in flight");
    release.send(()).unwrap();
    ended.recv_timeout(WAIT).expect("the fetch ended");
}

#[test]
fn dm_223_a_look_that_never_answers_stops_saying_loading_preview() {
    let fake = fake("look-never-answers");
    fake.no_large.store(true, Ordering::SeqCst);
    fake.no_medium.store(true, Ordering::SeqCst);
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    *source.look_says.lock().unwrap() = Some(looked(Verdict::Fine, None, 3840));
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "Loading preview");
    // The look is lost: its number is one no worker will answer, and it started long ago.
    {
        let mut hold = source.preview.lock().unwrap();
        let view = hold.as_mut().unwrap();
        view.loading = Some(u64::MAX);
        view.look_started = Instant::now() - LOOK_WAIT - Duration::from_secs(1);
    }
    draw_until(&mut source, harbour, |source, _| !source.thumbs.busy());
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "No preview");
}

#[test]
fn dm_220_a_held_original_with_no_preview_and_no_thumbnail_says_original_not_loading() {
    let fake = fake("no-preview-original");
    fake.no_large.store(true, Ordering::SeqCst);
    fake.no_medium.store(true, Ordering::SeqCst);
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    *source.look_says.lock().unwrap() = Some(looked(Verdict::Fine, None, 3840));
    assert_eq!(
        source.viewing(harbour).unwrap().preview_format,
        "Loading preview",
        "the look is still out"
    );
    // One answer: the look ends. Other tiles may still be on their way; the chip does not wait for them.
    let (go_on_tx, go_on_rx) = mpsc::channel::<()>();
    source.fetch_says = Some(Box::new(move |_progress, _cancel| {
        let _ = go_on_rx.recv();
        Ok(png())
    }));
    assert!(source.download_original(harbour));
    go_on_tx.send(()).unwrap();
    originals_until(&mut source, |answered| {
        answered.contains(&OriginalAnswer::Done(harbour))
    });
    draw_until(&mut source, harbour, |source, _| {
        source
            .preview
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|v| v.loading.is_none())
    });
    assert_eq!(source.viewing(harbour).unwrap().preview_format, "Original");
}

/// dm-232: the inputs the chip line prints for an original-only small PNG whose server preview is absent: no look
/// in flight, no stored preview, no thumbnail, this photo's own ask gone past its wait. Never Loading.
#[test]
fn dm_232_original_only_photo_with_no_server_preview_is_not_loading() {
    assert_eq!(chip_label(None, false, false, true), "Original");
    assert_eq!(chip_label(None, false, false, false), "No preview");
    // A busy_for that outlives its wait (a hung fetch) no longer counts: the caller passes waiting=false.
    assert_eq!(chip_label(Some(Shown::Medium), false, false, true), "Thumbnail");
    assert_eq!(chip_label(Some(Shown::Large), false, false, true), "");
    // Still really waiting: Loading.
    assert_eq!(chip_label(None, false, true, true), "Original");
    assert_eq!(chip_label(None, false, true, false), "Loading preview");
    assert_eq!(chip_label(Some(Shown::Large), false, true, true), "Loading preview");
    assert_eq!(chip_label(None, true, false, true), "Loading preview");
}

// ---------------------------------------------------------------------------
// fa2-photos: a photo is dated by when it was taken, not by when its row last changed
// ---------------------------------------------------------------------------

/// A local state of the given photos, each with its modified time and, where a list carried it, the date the uploading
/// device gave (the server's `created_at`: for an iPhone's backup the capture time).
fn taken_state(
    engine: &Engine<MemoryCredentials>,
    owner: &FakeAccount,
    photos: &[(&str, &str, i64, Option<i64>)],
) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    for (id, name, modified, taken) in photos {
        row(
            &db,
            id,
            &format!("Backups/Invented phone/Camera/{name}"),
            *modified,
            false,
        );
        if let Some(taken) = taken {
            db.set_server_created_at(id, *taken).unwrap();
        }
    }
    db.set_owner(&Identity::new(Some(&owner.user_id), Some(&owner.email)))
        .unwrap();
    drop(db);
    engine.use_local_state_for_test(path);
    dir
}

/// Run 2 of the VM lane (2026-12-14): after the lane replaced the thumbnails of 580 photos they all sat under "Today", and
/// the viewer said "Today 21:25" for pictures taken years earlier. Every row here changed today; the photos were taken
/// 40 and 400 days ago, one has no taken date. The days are the days they were taken (that one, dated by its modified
/// time, is today), and the counts of what dated them are the one log line's.
#[test]
fn fa2_the_days_are_the_days_the_photos_were_taken_whatever_their_rows_changed() {
    let fake = fake("taken-days");
    let engine = engine_at(&fake.fake.base);
    sign_in(&engine, &fake.first, &fake.first_phrase);
    let _dir = taken_state(
        &engine,
        &fake.first,
        &[
            (HARBOUR, "harbour.jpg", noon(0, 0), Some(noon(40, 0))),
            (SHOT, "shot.heic", noon(0, 60), Some(noon(40, 3_600))),
            (OLD, "old.png", noon(0, 30), Some(noon(400, 0))),
            (TRAM, "tram.mov", noon(0, 120), None),
        ],
    );
    let store = EngineThumbStore::new(engine.clone());
    let mut source = EnginePhotos::new(engine.clone(), store);
    open(&mut source);

    let today = Local::now().date_naive();
    let day_of = |days: i64| local(noon(days, 0)).date_naive();
    let titles: Vec<String> = source.days(None).into_iter().map(|day| day.title).collect();
    assert_eq!(
        titles,
        [
            "Today".to_string(),
            day_title(day_of(40), today),
            day_title(day_of(400), today)
        ],
        "the tram has no taken date and stands in with its modified time (today); the others are dated by when they were taken"
    );
    let counts: Vec<usize> = source.days(None).into_iter().map(|day| day.len).collect();
    assert_eq!(counts, [1, 2, 1]);
    assert_eq!(
        source.dates_logged,
        Some((3, 1)),
        "three dated by when they were taken, one by its modified time"
    );
}

/// The open photo's title and Details say when it was taken; "Changed" stays what the row says. A photo no list gave a
/// taken date for has no "Taken" line: nothing is said that is not known.
#[test]
fn fa2_the_open_photo_says_when_it_was_taken_and_when_it_changed() {
    let fake = fake("taken-open");
    let engine = engine_at(&fake.fake.base);
    sign_in(&engine, &fake.first, &fake.first_phrase);
    let taken_at = noon(40, 0) + 3 * 3_600 + 25 * 60;
    let _dir = taken_state(
        &engine,
        &fake.first,
        &[
            (HARBOUR, "harbour.jpg", noon(0, 0), Some(taken_at)),
            (TRAM, "tram.mov", noon(0, 120), None),
        ],
    );
    let store = EngineThumbStore::new(engine.clone());
    let mut source = EnginePhotos::new(engine.clone(), store);
    open(&mut source);
    let (harbour, tram) = (shown(&source)[1][0], shown(&source)[0][0]);

    let today = Local::now().date_naive();
    let taken = local(taken_at);
    let title = format!("{} {}", day_title(taken.date_naive(), today), taken.format("%H:%M"));
    assert_eq!(source.viewing(harbour).unwrap().taken, title);
    assert!(!title.starts_with("Today"), "{title}");

    let lines: Vec<(&str, String)> = source
        .details(harbour)
        .into_iter()
        .map(|line| (line.label, line.value))
        .collect();
    assert_eq!(
        lines[0],
        (
            "Taken",
            format!("{}, {}", day_title(taken.date_naive(), today), taken.format("%H:%M"))
        )
    );
    assert_eq!(
        lines[1],
        ("Changed", "Today, 12:00".to_string()),
        "what the row says stays"
    );

    // No taken date: dated by its modified time (said as Changed), and no Taken line.
    assert_eq!(source.viewing(tram).unwrap().taken, "Today 11:58");
    let lines: Vec<(&str, String)> = source
        .details(tram)
        .into_iter()
        .map(|line| (line.label, line.value))
        .collect();
    assert_eq!(lines[0], ("Changed", "Today, 11:58".to_string()));
    assert!(lines.iter().all(|(label, _)| *label != "Taken"), "{lines:?}");
}

/// A thumbnail replaced, a metadata row touched: the row's modified time moves to "now", the photo stays under the day it
/// was taken.
#[test]
fn fa2_a_row_touched_after_the_read_does_not_move_its_photo() {
    let fake = fake("taken-touched");
    let engine = engine_at(&fake.fake.base);
    sign_in(&engine, &fake.first, &fake.first_phrase);
    let dir = taken_state(
        &engine,
        &fake.first,
        &[
            (HARBOUR, "harbour.jpg", noon(30, 0), Some(noon(30, 0))),
            (SHOT, "shot.heic", noon(31, 0), Some(noon(31, 0))),
        ],
    );
    let store = EngineThumbStore::new(engine.clone());
    let mut source = EnginePhotos::new(engine.clone(), store);
    open(&mut source);
    let before = shown(&source);
    assert_eq!(before.len(), 2, "two days");
    let titles_before: Vec<String> = source.days(None).into_iter().map(|day| day.title).collect();

    // Everything is touched "now" (what the thumbnails' ops did before the sync kept the row's time).
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    row(
        &db,
        HARBOUR,
        "Backups/Invented phone/Camera/harbour.jpg",
        noon(0, 0),
        false,
    );
    row(&db, SHOT, "Backups/Invented phone/Camera/shot.heic", noon(0, 0), false);
    drop(db);
    source.refresh();
    settle(&mut source);
    assert_eq!(shown(&source), before, "the photos did not move");
    let titles_after: Vec<String> = source.days(None).into_iter().map(|day| day.title).collect();
    assert_eq!(titles_after, titles_before);
}

// ---------------------------------------------------------------------------
// fa2-photos: the Original. Said apart when the bytes came and cannot be shown; never downloaded twice
// ---------------------------------------------------------------------------

/// Run 2 and 3 of the VM lane: a 1.2 MB HEIC's bytes arrived (the file log said "download finished" and "Finder hydrate
/// ok=true") and the toast said "Couldn't download the original". A download that fails and bytes that came and cannot
/// be shown are two answers; only the first says the download failed.
#[test]
fn fa2_a_failed_download_and_bytes_that_cannot_be_shown_are_two_answers() {
    let fake = fake("original-two-answers");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];

    source.fetch_says = Some(Box::new(|_, _| Err(())));
    assert!(source.download_original(harbour));
    let answered = originals_until(&mut source, |answered| !answered.is_empty());
    assert_eq!(answered, [OriginalAnswer::Failed(harbour)], "the bytes did not come");
    assert_eq!(
        source.original_refused(harbour),
        None,
        "a download that failed is asked again"
    );

    source.fetch_says = Some(Box::new(|_, _| Ok(b"not a picture".to_vec())));
    assert!(source.download_original(harbour));
    let answered = originals_until(&mut source, |answered| !answered.is_empty());
    assert_eq!(
        answered,
        [OriginalAnswer::CannotShow(harbour)],
        "the bytes came and no picture could be made of them"
    );
}

/// Bytes that came and are not a picture are the same on every ask: the next press says so (the stage's words and the
/// system's app) without a download or a decode, and the library's note of what this Mac cannot show counts it.
#[test]
fn fa2_bytes_that_cannot_be_shown_are_not_downloaded_again() {
    let fake = fake("original-not-again");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    assert_eq!(source.original_refused(harbour), None);

    source.fetch_says = Some(Box::new(|_, _| Ok(b"not a picture".to_vec())));
    assert!(source.download_original(harbour));
    originals_until(&mut source, |answered| {
        answered.contains(&OriginalAnswer::CannotShow(harbour))
    });
    let words = source
        .original_refused(harbour)
        .expect("the next press is refused with words");
    assert!(words.contains("can\u{2019}t be shown at full size"), "{words}");
    assert!(words.contains(beebeeb_engine::device_word!()), "{words}");

    // A second press downloads nothing: no worker starts, and the fetch waiting is not used.
    source.fetch_says = Some(Box::new(|_, _| Ok(png())));
    assert!(!source.download_original(harbour));
    assert!(source.fetch_says.is_some(), "nothing was downloaded a second time");
    assert!(source.pump().originals.is_empty());
}

/// Pressing Original again for the photo whose original is already decoded and held (back to the preview, and again)
/// shows it at once: nothing is downloaded or read a second time.
#[test]
fn fa2_a_second_press_shows_the_held_original_and_downloads_nothing() {
    let fake = fake("original-held");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];

    source.fetch_says = Some(Box::new(|progress, _| {
        progress(0, 4_000);
        progress(4_000, 4_000);
        Ok(png())
    }));
    assert!(source.download_original(harbour));
    originals_until(&mut source, |answered| {
        answered.contains(&OriginalAnswer::Done(harbour))
    });
    assert!(source.original(harbour).is_some());

    // The second press: a download would use the fetch waiting here.
    source.fetch_says = Some(Box::new(|_, _| Ok(png())));
    assert!(source.download_original(harbour));
    let again = originals_until(&mut source, |answered| {
        answered.contains(&OriginalAnswer::Done(harbour))
    });
    assert_eq!(
        again,
        [OriginalAnswer::Done(harbour)],
        "shown at once, no progress to wait for"
    );
    assert!(source.fetch_says.is_some(), "nothing was downloaded a second time");
    assert!(source.original(harbour).is_some(), "the original is still held");

    // Another photo's press is another original: the earlier one is wiped (the old png, on the day of ten days ago).
    let other = shown(&source)[1][0];
    source.fetch_says = Some(Box::new(|_, _| Ok(png())));
    assert!(source.download_original(other));
    originals_until(&mut source, |answered| answered.contains(&OriginalAnswer::Done(other)));
    assert!(source.original(harbour).is_none() && source.original(other).is_some());
}

/// The late-answer variant: what the system (Finder's copy, the download) delivers a moment late is shown when it comes,
/// with no failure on the way and the bar moving until then.
#[test]
fn fa2_an_original_that_arrives_late_is_still_shown_without_a_failure() {
    let fake = fake("original-late");
    let (_engine, mut source, _store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];

    source.fetch_says = Some(Box::new(|progress, _| {
        progress(0, 4_000);
        std::thread::sleep(Duration::from_millis(700));
        progress(4_000, 4_000);
        Ok(png())
    }));
    assert!(source.download_original(harbour));
    let answered = originals_until(&mut source, |answered| {
        answered.contains(&OriginalAnswer::Done(harbour))
    });
    assert!(
        answered
            .iter()
            .all(|a| !matches!(a, OriginalAnswer::Failed(_) | OriginalAnswer::CannotShow(_))),
        "{answered:?}"
    );
    assert!(
        answered.iter().any(|a| matches!(
            a,
            OriginalAnswer::Progress {
                done: 0,
                total: 4_000,
                ..
            }
        )),
        "the bar was at the start while it waited: {answered:?}"
    );
    assert!(source.original(harbour).is_some());
}

/// The copy this Mac already holds (Finder's, delivered by the File Provider) is the original's bytes: nothing is asked of
/// Beebeeb for it. A photo whose copy is not here yet (online only, or the system has not delivered it) is downloaded, and
/// the bytes come the same way whenever they arrive.
#[test]
fn fa2_the_copy_the_file_provider_delivered_is_read_and_a_photo_not_yet_here_is_downloaded() {
    use beebeeb_engine::file_provider_port::{FinderCopiesPort, with_finder_copies};
    use std::sync::atomic::AtomicBool;
    let fake = fake("original-finder-copy");
    let (engine, _source, _store, dir) = signed_in(&fake);
    let session = engine.session_turn();
    let cancel = AtomicBool::new(false);
    let progress = |_: u64, _: u64| {};
    let bytes = png();

    // The photo is on this Mac: Finder holds its whole copy, at the version Beebeeb has.
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let mut entry = db.get_file(HARBOUR).unwrap().unwrap();
    entry.status = FileStatus::Local;
    entry.size_bytes = i64::try_from(bytes.len()).unwrap();
    db.upsert_file(&entry).unwrap();
    let mut contract = db.get_file_contract_state(HARBOUR).unwrap().unwrap();
    (
        contract.current_version,
        contract.local_base_version,
        contract.local_hash,
    ) = (1, 1, Some(beebeeb_engine::engine_bridge::sha256_hex(&bytes)));
    db.set_file_contract_state(&contract).unwrap();
    let finder = tempfile::tempdir().unwrap();
    let copy = finder.path().join("harbour.png");
    std::fs::write(&copy, &bytes).unwrap();
    let port = Arc::new(FinderCopiesPort::default());
    port.put(HARBOUR, &copy);

    let got = with_finder_copies(port.clone(), || {
        original_bytes(&engine, session, HARBOUR, &progress, &cancel)
    });
    let (read, from) = got.expect("the copy Finder holds is read");
    assert_eq!(from, BytesFrom::ThisMac);
    assert_eq!(read.as_slice(), bytes.as_slice());
    let chunks = |fake: &Fake| {
        fake.fake
            .requests()
            .iter()
            .filter(|r| r.path.contains("/chunk"))
            .count()
    };
    assert_eq!(chunks(&fake), 0, "nothing was downloaded for a copy this Mac holds");

    // The system has not delivered the copy yet (Finder's place holds none): the download is the way, whenever it comes.
    let late = Arc::new(FinderCopiesPort::default());
    let got = with_finder_copies(late, || original_bytes(&engine, session, HARBOUR, &progress, &cancel));
    let (read, from) = got.expect("the download brings the bytes");
    assert_eq!(from, BytesFrom::Download);
    assert_eq!(read.as_slice(), b"not read here");
    assert!(chunks(&fake) > 0, "the bytes came from Beebeeb");
}

/// A held original is the version it was read at: when a library read finds the file changed (another device saved a new
/// version), pressing Original reads it anew instead of showing the earlier picture.
#[test]
fn fa2_a_held_original_of_a_file_that_changed_is_read_anew() {
    let fake = fake("original-changed");
    let (_engine, mut source, _store, dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    source.fetch_says = Some(Box::new(|_, _| Ok(png())));
    assert!(source.download_original(harbour));
    originals_until(&mut source, |answered| {
        answered.contains(&OriginalAnswer::Done(harbour))
    });
    assert!(source.original(harbour).is_some());

    // The file's row moves on (a new version came in): the next read of the library sees it.
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    row(&db, HARBOUR, "Trip/Invented harbour.jpg", noon(0, 0) + 600, false);
    drop(db);
    source.refresh();
    settle(&mut source);
    assert!(
        source.original(harbour).is_none(),
        "the earlier version's picture is not held any more"
    );

    source.fetch_says = Some(Box::new(|_, _| Ok(png())));
    assert!(source.download_original(harbour));
    originals_until(&mut source, |answered| {
        answered.contains(&OriginalAnswer::Done(harbour))
    });
    assert!(source.fetch_says.is_none(), "the new version was read anew");
}

/// win-14: a photo opened from the grid shows the tile the grid holds at its first draw (never an empty box while a
/// thumbnail exists); the whole picture replaces it once it is in.
#[test]
fn win_14_an_opened_photo_shows_the_held_thumbnail_at_the_first_draw_then_the_whole_one() {
    let fake = fake("open-at-once");
    let (_engine, mut source, store, _dir) = signed_in(&fake);
    open(&mut source);
    let harbour = shown(&source)[0][0];
    settle(&mut source);
    fetch(&store, HARBOUR, || assert!(source.thumbnail(harbour, Shape::Square).is_none()));
    assert!(source.thumbnail(harbour, Shape::Square).is_some(), "the grid holds its tile");

    // The first draw of the open photo: nothing whole is here yet, the tile shows.
    let first = source.thumbnail(harbour, Shape::Preview).expect("a picture at the first draw");
    assert_eq!(first.size(), (20, 20), "the grid's tile");
    draw_until(&mut source, harbour, |_, picture| {
        picture.is_some_and(|p| p.size() != (20, 20))
    });
}
