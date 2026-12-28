//! The thumbnail store's own rules, without an engine call: how much it holds and what goes first. What it asks
//! the engine, and whose pictures it hands out, is tested with the Photos source against the engine's fake accounts
//! (`photos_tests.rs`).

use super::*;

/// A picture a draw looked at `ago` ago.
fn picture(bytes: usize, ago: Duration) -> Held {
    let now = Instant::now();
    Held::Picture {
        pixels: Pixels::new(),
        bytes,
        used: now.checked_sub(ago).expect("a clock that has run this long"),
        fetched: now,
    }
}

fn key(n: usize) -> Key {
    (format!("file-{n}"), Ask::Picture(ThumbCut::Square))
}

fn put(inner: &mut Inner, n: usize, bytes: usize, ago: Duration) {
    inner.held.insert(key(n), picture(bytes, ago));
    inner.bytes += bytes;
}

const LONG_AGO: Duration = Duration::from_secs(30);

#[test]
fn at_most_the_cap_of_pictures_is_held_and_the_ones_not_looked_at_for_longest_go() {
    let mut inner = Inner::default();
    for n in 0..MAX_PICTURES + 5 {
        // The lower the number, the longer ago it was looked at.
        put(
            &mut inner,
            n,
            10,
            LONG_AGO + Duration::from_millis((MAX_PICTURES + 5 - n) as u64),
        );
    }
    // What is no picture is never counted and never dropped for room.
    inner.held.insert(("a-video".into(), Ask::Length), Held::Length(41));
    assert!(inner.make_room(Instant::now()));
    assert_eq!(inner.pictures(), MAX_PICTURES);
    assert_eq!(inner.bytes, MAX_PICTURES * 10);
    for n in 0..5 {
        assert!(
            !inner.held.contains_key(&key(n)),
            "the five not looked at for longest went"
        );
    }
    assert!(inner.held.contains_key(&key(5)) && inner.held.contains_key(&key(MAX_PICTURES + 4)));
    assert!(inner.held.contains_key(&("a-video".to_string(), Ask::Length)));
}

#[test]
fn at_most_the_cap_of_bytes_is_held() {
    let mut inner = Inner::default();
    let each = MAX_BYTES / 4;
    for n in 0..6 {
        put(&mut inner, n, each, LONG_AGO + Duration::from_millis(6 - n as u64));
    }
    assert!(inner.make_room(Instant::now()));
    assert_eq!(inner.pictures(), 4);
    assert!(inner.bytes <= MAX_BYTES);
    assert!(!inner.held.contains_key(&key(0)) && !inner.held.contains_key(&key(1)));
}

#[test]
fn a_picture_a_draw_still_looks_at_is_never_dropped_for_room() {
    let mut inner = Inner::default();
    // A grid with more pictures than the store holds, every one of them drawn just now.
    for n in 0..MAX_PICTURES {
        put(&mut inner, n, 10, Duration::ZERO);
    }
    let now = Instant::now();
    assert!(
        !inner.has_room(now),
        "full of pictures that are looked at: nothing more is asked for"
    );
    put(&mut inner, MAX_PICTURES, 10, Duration::ZERO);
    assert!(!inner.make_room(now), "and nothing is pushed out");
    assert_eq!(inner.pictures(), MAX_PICTURES + 1);
    // One that left the screen is the only one that goes.
    put(&mut inner, MAX_PICTURES + 1, 10, LONG_AGO);
    assert!(inner.has_room(now), "there is one to drop for a new picture");
    inner.make_room(now);
    assert!(!inner.held.contains_key(&key(MAX_PICTURES + 1)));
    assert_eq!(
        inner.pictures(),
        MAX_PICTURES + 1,
        "every picture that is looked at stayed"
    );
}

#[test]
fn wishes_are_fetched_in_the_order_they_were_drawn_and_one_no_draw_repeats_is_dropped() {
    let mut inner = Inner::default();
    let stamp: Stamp = (beebeeb_engine::account::SessionGeneration::for_test(3), None);
    let now = Instant::now();
    let long_ago = now.checked_sub(LONG_AGO).unwrap();
    // The first tile's wish was not repeated by any draw since: its tile left the screen.
    inner.wishes.push_back((key(0), stamp.clone(), long_ago));
    inner.wishes.push_back((key(1), stamp.clone(), now));
    inner.wishes.push_back((key(2), stamp.clone(), now));
    assert_eq!(
        inner.next_wish(now).map(|wish| wish.0),
        Some(key(1)),
        "the top of what is on screen first"
    );
    assert_eq!(inner.next_wish(now).map(|wish| wish.0), Some(key(2)));
    assert_eq!(inner.next_wish(now), None);
    assert!(
        inner.wishes.is_empty(),
        "the one that left the screen was dropped unfetched"
    );
}

#[test]
fn the_store_asks_while_a_wish_waits_or_a_fetch_is_in_flight_and_not_for_an_owed_redraw() {
    let mut inner = Inner::default();
    let stamp: Stamp = (beebeeb_engine::account::SessionGeneration::for_test(3), None);
    let now = Instant::now();
    assert!(!inner.asking(), "nothing on screen wants a picture: the fill may fetch");
    inner.wishes.push_back((key(0), stamp, now));
    assert!(inner.asking(), "a wish waits");
    let (wished, _) = inner.next_wish(now).unwrap();
    inner.in_flight.push(wished.clone());
    assert!(inner.asking(), "its fetch is in flight");
    inner.in_flight.clear();
    inner.take_in(wished, Err(ThumbRefused::Failed), now);
    assert!(inner.retry_pending());
    assert!(!inner.asking(), "a redraw owed in five seconds does not hold the fill");
}

#[test]
fn a_look_under_another_stamp_drops_everything() {
    let mut inner = Inner::default();
    let turn = beebeeb_engine::account::SessionGeneration::for_test(7);
    let first: Stamp = (turn, Some("one@example.eu".into()));
    inner.look(&first);
    put(&mut inner, 1, 10, Duration::ZERO);
    inner.wishes.push_back((key(2), first.clone(), Instant::now()));
    inner.in_flight.push(key(3));
    inner.look(&first);
    assert_eq!(inner.pictures(), 1, "the same stamp keeps what is held");
    // The same session number, another account.
    let second: Stamp = (turn, Some("two@example.eu".into()));
    inner.look(&second);
    assert_eq!((inner.pictures(), inner.bytes), (0, 0));
    assert!(inner.wishes.is_empty() && inner.in_flight.is_empty());
}

#[test]
fn a_length_is_written_as_a_tile_writes_it() {
    assert_eq!(length_words(41), "0:41");
    assert_eq!(length_words(125), "2:05");
}

fn stamp_of_test() -> Stamp {
    (beebeeb_engine::account::SessionGeneration::for_test(3), None)
}

/// A store filled to three quarters of the byte cap with pictures every draw looks at now.
fn three_quarters_full() -> Inner {
    let mut inner = Inner::default();
    for n in 0..3 {
        put(&mut inner, n, MAX_BYTES / 4, Duration::ZERO);
    }
    inner
}

/// A picture of `bytes` taken in as a fetch's answer.
fn arrives(inner: &mut Inner, n: usize, bytes: usize, now: Instant) {
    inner.take_in(key(n), Ok(picture(bytes, Duration::ZERO)), now);
}

#[test]
fn a_grid_over_the_byte_cap_is_fetched_until_it_is_full_and_then_left_alone() {
    const EACH: usize = 320 * 320 * 4;
    let fits = MAX_BYTES / EACH;
    let tiles = fits + 12;
    let stamp = stamp_of_test();
    let mut inner = Inner::default();
    let start = Instant::now();
    let (mut fetches, mut quiet_rounds) = (0, 0);
    for round in 0..30u32 {
        let now = start + Duration::from_millis(16) * round;
        // A draw: every tile looks at its picture, or wishes for one.
        for n in 0..tiles {
            if let Some(Held::Picture { used, .. }) = inner.held.get_mut(&key(n)) {
                *used = now;
            } else {
                inner.wish(key(n), stamp.clone(), now, false);
            }
        }
        let queued = inner.wishes.len();
        let mut fetched = 0;
        while let Some((wished, _)) = inner.next_wish(now) {
            fetched += 1;
            inner.take_in(wished, Ok(picture(EACH, Duration::ZERO)), now);
        }
        fetches += fetched;
        let arrived = std::mem::take(&mut inner.arrived);
        if round >= 10 {
            assert_eq!(queued, 0, "round {round}: the draw asked for pictures that cannot stay");
            assert_eq!(fetched, 0, "round {round}: something was fetched");
            assert!(!arrived, "round {round}: an arrival was reported");
            quiet_rounds += 1;
        }
    }
    assert_eq!(quiet_rounds, 20);
    assert!(fetches <= fits + WORKERS, "{fetches} fetches for room for {fits}");
    assert_eq!(inner.pictures(), fits);
    assert!(inner.bytes <= MAX_BYTES);
}

#[test]
fn a_picture_that_could_not_stay_is_not_reported() {
    let mut inner = three_quarters_full();
    let now = Instant::now();
    let before = inner.bytes;
    assert!(inner.has_room(now));
    arrives(&mut inner, 10, MAX_BYTES / 2, now);
    assert!(!inner.held.contains_key(&key(10)));
    assert_eq!(inner.bytes, before);
    assert!(!inner.arrived, "a picture that did not stay is not reported");
    assert!(!inner.has_room(now), "and nothing more is asked for");
}

#[test]
fn room_made_later_lets_the_grid_ask_again() {
    let stamp = stamp_of_test();
    // (a) a picture nobody looks at any more.
    let mut inner = three_quarters_full();
    let now = Instant::now();
    arrives(&mut inner, 10, MAX_BYTES / 2, now);
    assert!(!inner.has_room(now));
    if let Some(Held::Picture { used, .. }) = inner.held.get_mut(&key(0)) {
        *used = now.checked_sub(WISH_LIVES).expect("a clock that has run this long");
    }
    assert!(inner.has_room(now));
    assert!(inner.wish(key(11), stamp.clone(), now, false));
    let (wished, _) = inner.next_wish(now).expect("the wish is handed out");
    inner.take_in(wished, Ok(picture(MAX_BYTES / 2, Duration::ZERO)), now);
    assert!(inner.held.contains_key(&key(11)) && !inner.held.contains_key(&key(0)));
    assert!(inner.arrived);
    assert!(!inner.full, "a picture that left made room: the mark is gone");
    // (b) a file that was dropped.
    let mut inner = three_quarters_full();
    arrives(&mut inner, 10, MAX_BYTES / 2, now);
    assert!(!inner.has_room(now));
    inner.drop_file("file-1");
    assert!(inner.has_room(now));
    assert!(inner.wish(key(12), stamp, now, false));
    let (wished, _) = inner.next_wish(now).expect("the wish is handed out");
    inner.take_in(wished, Ok(picture(MAX_BYTES / 4, Duration::ZERO)), now);
    assert!(inner.held.contains_key(&key(12)));
    assert!(inner.arrived);
}

#[test]
fn a_refresh_that_cannot_stay_keeps_the_picture_that_was_held() {
    let stamp = stamp_of_test();
    let mut inner = three_quarters_full();
    let now = Instant::now();
    let before = inner.bytes;
    arrives(&mut inner, 0, MAX_BYTES * 3 / 4, now);
    assert!(
        matches!(inner.held.get(&key(0)), Some(Held::Picture { bytes, .. }) if *bytes == MAX_BYTES / 4),
        "the tile keeps the picture it had"
    );
    assert_eq!(inner.bytes, before);
    assert!(!inner.arrived);
    // Full: a held picture is still refreshed, one that is not held is not asked for.
    inner.wishes.push_back((key(50), stamp.clone(), now));
    inner.wishes.push_back((key(0), stamp, now));
    assert_eq!(inner.next_wish(now).map(|wish| wish.0), Some(key(0)));
    assert_eq!(inner.next_wish(now), None);
}

#[test]
fn a_fetch_that_failed_for_a_passing_reason_owes_one_redraw_and_no_more() {
    let mut inner = Inner::default();
    let t = Instant::now();
    inner.take_in(key(1), Err(ThumbRefused::Offline), t);
    assert!(inner.retry_pending());
    assert!(!inner.retry_due(t + TRY_AGAIN_AFTER - Duration::from_millis(1)));
    assert!(inner.retry_pending());
    assert!(inner.retry_due(t + TRY_AGAIN_AFTER));
    assert!(!inner.retry_due(t + TRY_AGAIN_AFTER));
    assert!(!inner.retry_pending());
    // The redraw failed too: nothing more is owed.
    let t2 = t + TRY_AGAIN_AFTER + Duration::from_secs(1);
    inner.take_in(key(1), Err(ThumbRefused::Failed), t2);
    assert!(!inner.retry_pending());
    assert!(!inner.retry_due(t2 + Duration::from_secs(3600)));
    // A picture at last.
    let t3 = t2 + Duration::from_secs(60);
    arrives(&mut inner, 1, 10, t3);
    assert!(matches!(inner.held.get(&key(1)), Some(Held::Picture { .. })));
    assert!(inner.arrived);
}

/// win/094: the open photo says "Loading preview" until it is drawn again, so its first "there is none" is an arrival.
/// Only its first (a later ask must not make the window draw and ask on and on), and never a tile's.
#[test]
fn the_open_photos_first_no_is_told_once_and_a_tiles_is_not() {
    let mut inner = Inner {
        first: Some(key(1).0),
        ..Inner::default()
    };
    let t = Instant::now();
    inner.take_in(key(2), Err(ThumbRefused::NoThumbnail), t);
    assert!(!inner.arrived, "a tile");
    inner.take_in(key(1), Err(ThumbRefused::NoThumbnail), t);
    assert!(std::mem::take(&mut inner.arrived), "the open photo");
    inner.take_in(key(1), Err(ThumbRefused::NoThumbnail), t + ASK_AGAIN_AFTER);
    assert!(!inner.arrived, "asked again: told already");
}

#[test]
fn what_cannot_get_better_by_waiting_owes_no_redraw() {
    let mut inner = Inner::default();
    let t = Instant::now();
    inner.take_in(key(1), Err(ThumbRefused::NoThumbnail), t);
    inner.take_in(key(2), Err(ThumbRefused::Unreadable), t);
    assert!(matches!(inner.held.get(&key(1)), Some(Held::Nothing { .. })));
    assert!(matches!(inner.held.get(&key(2)), Some(Held::Nothing { .. })));
    assert!(!inner.retry_pending());
    assert!(!inner.retry_due(t + Duration::from_secs(3600)));
    for (n, refused) in [
        (3, ThumbRefused::NotSignedIn),
        (4, ThumbRefused::SessionEnded),
        (5, ThumbRefused::NotYours),
    ] {
        inner.take_in(key(n), Err(refused), t);
        assert!(
            !inner.held.contains_key(&key(n)),
            "a refusal for the session keeps nothing"
        );
    }
    // A failed refresh keeps the picture and owes nothing.
    put(&mut inner, 6, 10, Duration::ZERO);
    inner.take_in(key(6), Err(ThumbRefused::Offline), t);
    assert!(matches!(inner.held.get(&key(6)), Some(Held::Picture { .. })));
    assert!(!inner.retry_pending());
}

mod local_decode {
    use std::io::{Cursor, Read, Write};
    use std::sync::{Arc, Mutex};

    use beebeeb_media_protocol::image::{ImageAnswer, ImageRefusal};
    use beebeeb_media_protocol::write_msg;

    use crate::engine_host::media::decode_over;

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn answer(a: &ImageAnswer) -> Box<dyn Read + Send> {
        let mut out = Vec::new();
        write_msg(&mut out, a).unwrap();
        Box::new(Cursor::new(out))
    }

    #[test]
    fn pixels_of_the_asked_size_come_back() {
        let rgba = vec![7u8; 2 * 2 * 4];
        let from = answer(&ImageAnswer::Pixels {
            width: 2,
            height: 2,
            rgba: rgba.clone(),
        });
        let got = decode_over(from, Box::new(Sink::default()), b"pic", 512).unwrap();
        assert_eq!((got.width, got.height, got.rgba.to_vec()), (2, 2, rgba));
    }

    #[test]
    fn a_picture_over_what_was_asked_is_refused() {
        let from = answer(&ImageAnswer::Pixels {
            width: 8,
            height: 2,
            rgba: vec![0; 64],
        });
        assert!(matches!(
            decode_over(from, Box::new(Sink::default()), b"pic", 4),
            Err(ImageRefusal::Damaged)
        ));
    }

    #[test]
    fn a_refusal_is_passed_on_and_no_helper_means_no_decoder() {
        let from = answer(&ImageAnswer::Refused(ImageRefusal::NoDecoder));
        assert!(matches!(
            decode_over(from, Box::new(Sink::default()), b"pic", 64),
            Err(ImageRefusal::NoDecoder)
        ));
        assert!(matches!(
            crate::engine_host::media::decode_picture(b"x", 64),
            Err(ImageRefusal::NoDecoder)
        ));
    }

    #[test]
    fn only_a_server_with_no_thumbnail_lets_the_one_made_here_be_sent() {
        use crate::engine_host::thumbs::server_has_none;
        use beebeeb_engine::app::photos_api::ThumbRefused;
        // A stored picture that does not decode exists on the server: never replaced from here.
        assert!(server_has_none(ThumbRefused::NoThumbnail));
        for other in [
            ThumbRefused::Unreadable,
            ThumbRefused::Offline,
            ThumbRefused::Failed,
            ThumbRefused::NotSignedIn,
            ThumbRefused::SessionEnded,
            ThumbRefused::NotYours,
        ] {
            assert!(!server_has_none(other));
        }
    }

    #[test]
    fn a_thumbnail_made_here_is_cut_to_the_middle_like_a_stored_one() {
        use beebeeb_engine::app::photos_api::{ThumbCut, ThumbPixels};

        use crate::engine_host::thumbs::cut_made_here;

        // 4 wide, 2 high: each pixel says its column.
        let whole = || ThumbPixels {
            session: beebeeb_engine::account::SessionGeneration::for_test(1),
            width: 4,
            height: 2,
            rgba: zeroize::Zeroizing::new((0..8u8).flat_map(|i| [i % 4; 4]).collect()),
        };
        let square = cut_made_here(whole(), ThumbCut::Square);
        assert_eq!((square.width, square.height), (2, 2));
        assert_eq!(square.rgba.to_vec(), [1u8, 2, 1, 2].iter().flat_map(|c| [*c; 4]).collect::<Vec<u8>>());
        let large = cut_made_here(whole(), ThumbCut::SquareLarge);
        assert_eq!((large.width, large.height), (2, 2));
        let strip = cut_made_here(whole(), ThumbCut::Strip);
        assert_eq!((strip.width, strip.height), (1, 2));
        let same = cut_made_here(whole(), ThumbCut::Whole);
        assert_eq!((same.width, same.height, same.rgba.len()), (4, 2, 32));
        // A length that does not match its size is never indexed.
        let short = cut_made_here(ThumbPixels { rgba: zeroize::Zeroizing::new(vec![0; 5]), ..whole() }, ThumbCut::Square);
        assert_eq!(short.rgba.len(), 5);
    }

    #[test]
    fn a_heif_is_told_from_a_cameras_raw_by_its_first_bytes() {
        use crate::engine_host::media::looks_like_heif;
        assert!(looks_like_heif(b"\0\0\0\x18ftypheic\0\0\0\0"));
        assert!(!looks_like_heif(b"\0\0\0\x18ftypcrx \0\0\0\0"));
        assert!(!looks_like_heif(b"II*\0\x08\0\0\0"));
        assert!(!looks_like_heif(b"ftyp"));
    }
}

// ---- dm-156: the fill of the preview store ----------------------------------------------------------------------

mod fill {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use beebeeb_engine::account::SessionGeneration;
    use beebeeb_engine::app::photo_previews_api::PreviewsRefused;
    use beebeeb_engine::app::photos_api::ThumbRefused;
    use beebeeb_engine::photo_previews::PreviewState;

    use super::super::prefetch::{End, FillPhoto, FillSource, fill};
    use super::*;

    /// An engine that is not one: counts what the fill asks, keeps each picture's size, and can be locked.
    struct Fake {
        session: SessionGeneration,
        mediums: AtomicUsize,
        previews: AtomicUsize,
        stored: AtomicUsize,
        cap: usize,
        medium_size: usize,
        preview_size: usize,
        /// The session ends after this many medium thumbnails.
        lock_after: usize,
        locked: AtomicBool,
        paused: AtomicBool,
    }

    fn fake(cap: usize, lock_after: usize) -> Fake {
        Fake {
            session: SessionGeneration::for_test(1),
            mediums: AtomicUsize::new(0),
            previews: AtomicUsize::new(0),
            stored: AtomicUsize::new(0),
            cap,
            medium_size: 10,
            preview_size: 100,
            lock_after,
            locked: AtomicBool::new(false),
            paused: AtomicBool::new(false),
        }
    }

    impl FillSource for Fake {
        fn session_is(&self, _: SessionGeneration) -> bool {
            !self.locked.load(Ordering::SeqCst)
        }
        fn held(&self) -> bool {
            self.paused.load(Ordering::SeqCst)
        }
        fn medium(&self, _: SessionGeneration, _: &str) -> Result<(), ThumbRefused> {
            if self.mediums.fetch_add(1, Ordering::SeqCst) + 1 >= self.lock_after {
                self.locked.store(true, Ordering::SeqCst);
            }
            self.stored.fetch_add(self.medium_size, Ordering::SeqCst);
            Ok(())
        }
        fn preview_states(&self, _: SessionGeneration) -> Result<HashMap<String, PreviewState>, PreviewsRefused> {
            Ok((0..1000)
                .map(|n| {
                    let id = format!("p{n}");
                    (
                        id.clone(),
                        PreviewState {
                            id,
                            has_preview: true,
                            format: None,
                            px: Some(1600),
                            bytes: Some(self.preview_size as u64),
                            updated_at: Some(1),
                            size: Some(1),
                        },
                    )
                })
                .collect())
        }
        fn preview(&self, _: SessionGeneration, _: &str, _: &PreviewState) -> Result<(), ThumbRefused> {
            self.previews.fetch_add(1, Ordering::SeqCst);
            self.stored.fetch_add(self.preview_size, Ordering::SeqCst);
            Ok(())
        }
        fn usage(&self, _: SessionGeneration) -> Option<(u64, u64)> {
            Some((self.stored.load(Ordering::SeqCst) as u64, self.cap as u64))
        }
    }

    fn photos(n: usize) -> Vec<FillPhoto> {
        (0..n)
            .map(|n| FillPhoto {
                id: format!("p{n}"),
                video: false,
            })
            .collect()
    }

    const POLL: Duration = Duration::from_millis(5);

    #[test]
    fn the_fill_keeps_every_thumbnail_and_then_the_newest_500_previews() {
        let source = fake(usize::MAX, usize::MAX);
        let done = fill(&source, source.session, &photos(800), POLL);
        assert_eq!((done.thumbnails, done.previews, done.end), (800, 500, End::Done));
    }

    #[test]
    fn the_fill_stops_at_the_cap_and_never_goes_past_it() {
        // Room for the 20 thumbnails and two previews: the third preview would not fit.
        let source = fake(20 * 10 + 2 * 100, usize::MAX);
        let done = fill(&source, source.session, &photos(20), POLL);
        assert_eq!((done.thumbnails, done.previews, done.end), (20, 2, End::Cap));
        assert!(source.stored.load(Ordering::SeqCst) <= source.cap);
        // A cap that thumbnails alone reach ends it in the thumbnail phase, within one check's steps.
        let tight = fake(50, usize::MAX);
        let done = fill(&tight, tight.session, &photos(100), POLL);
        assert_eq!((done.previews, done.end), (0, End::Cap));
        assert!(done.thumbnails <= 5 + 16);
    }

    #[test]
    fn the_fill_stops_when_the_session_ends() {
        let source = fake(usize::MAX, 7);
        let done = fill(&source, source.session, &photos(100), POLL);
        assert_eq!((done.thumbnails, done.previews, done.end), (7, 0, End::SessionEnded));
    }

    #[test]
    fn the_fill_waits_while_paused_and_goes_on_after() {
        let source = std::sync::Arc::new(fake(usize::MAX, usize::MAX));
        source.paused.store(true, Ordering::SeqCst);
        let worker = {
            let source = source.clone();
            std::thread::spawn(move || fill(&*source, source.session, &photos(3), POLL))
        };
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(source.mediums.load(Ordering::SeqCst), 0, "nothing is fetched while paused");
        source.paused.store(false, Ordering::SeqCst);
        let done = worker.join().unwrap();
        assert_eq!((done.thumbnails, done.end), (3, End::Done));
    }
}
