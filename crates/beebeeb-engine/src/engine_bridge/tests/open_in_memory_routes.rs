//! `EngineBridge::open_in_memory` on every download route (a viewer's open): the pinned per-chunk API route, the
//! direct route from storage, and the route of a file whose metadata names no version. Each test names the route
//! it ran by what the loopback pair saw. The failure kinds are the ones a viewer shows
//! (`app::viewer_api::failure`), read from the error each route really makes.
//!
//! Against `direct_download::test_support`'s loopback pair, or a loopback mock of this file's own for metadata
//! that does not tell the truth about the file's size. Never the network; every key and byte is invented.

use std::collections::VecDeque;

use serde_json::{Value, json};

use super::*;
use crate::app::viewer_api::{OpenFileError, failure};
use crate::direct_download::Transport;
use crate::direct_download::test_support::{
    ApiScript, GrantScript, Mock, Pair, Reply, Seen, StorageScript, Version, content, file_key,
};
use crate::engine_bridge::open_in_memory::{CAPPED_FRAME_ROOM, body_cap};

const KEY: [u8; 32] = [43; 32];
const STRIDE: u64 = 1024;
/// 11 chunks: ten full ones and 77 bytes.
const SIZE: usize = 10 * 1024 + 77;
const NO_LIMIT: u64 = 1 << 20;

fn bridge_on(dir: &Path, base: &str, transport: Transport) -> EngineBridge {
    let bridge = test_bridge_with_api(&dir.join("state.db"), base.to_string(), KEY);
    seed_bridge_row(
        &bridge,
        TEST_FILE_ID,
        "Invented/open.bin",
        None,
        FileStatus::CloudOnly,
        SIZE as i64,
    );
    bridge.seams.use_transport(transport);
    bridge
}

/// What the open came to, in a shape a test compares.
#[derive(Debug, PartialEq, Eq)]
enum Came {
    Opened(Vec<u8>),
    TooLarge(u64),
    /// Given up while it downloaded, with this much plaintext held; and whether it was a chunk's body that was
    /// given up as it streamed (`false`: a decrypted chunk was dropped before it was added).
    OverLimit(u64, bool),
    Refused(OpenFileError),
}

async fn open(bridge: &EngineBridge, max: u64) -> Came {
    match bridge.open_in_memory(TEST_FILE_ID, max, None).await {
        Ok(InMemoryOpen::Opened(bytes)) => Came::Opened(bytes.to_vec()),
        Ok(InMemoryOpen::TooLarge { size }) => Came::TooLarge(size),
        Ok(InMemoryOpen::OverLimit { held, body_given_up }) => Came::OverLimit(held, body_given_up),
        Err(error) => Came::Refused(failure(error)),
    }
}

fn pinned_chunk_requests(pair: &Pair) -> usize {
    pair.api_chunk_requests()
        .iter()
        .filter(|seen| seen.query().contains("object_version_id="))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pinned_file_opens_by_the_pinned_api_route() {
    let dir = tempfile::tempdir().unwrap();
    let pair = Pair::start(KEY, TEST_FILE_ID, STRIDE, SIZE);
    let bridge = bridge_on(dir.path(), &pair.api.base, Transport::Api);
    assert_eq!(open(&bridge, NO_LIMIT).await, Came::Opened(pair.plain()));
    assert_eq!(
        pinned_chunk_requests(&pair),
        11,
        "every chunk, each bound to the version"
    );
    assert_eq!(pair.api_chunk_requests().len(), 11, "and no unpinned request");
    assert_eq!(pair.storage_requests(), 0);
    // Nothing about the file is recorded.
    assert_eq!(
        bridge.db.get_file(TEST_FILE_ID).unwrap().unwrap().status,
        FileStatus::CloudOnly
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pinned_file_opens_by_the_direct_route() {
    let dir = tempfile::tempdir().unwrap();
    let pair = Pair::start(KEY, TEST_FILE_ID, STRIDE, SIZE);
    let bridge = bridge_on(dir.path(), &pair.api.base, Transport::Auto);
    assert_eq!(open(&bridge, NO_LIMIT).await, Came::Opened(pair.plain()));
    assert_eq!(pair.storage_requests(), 11, "every chunk came from storage");
    assert_eq!(pair.api_chunk_requests().len(), 0);
    assert_eq!(
        bridge.db.get_file(TEST_FILE_ID).unwrap().unwrap().status,
        FileStatus::CloudOnly
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pinned_file_over_the_limit_is_refused_before_anything_is_asked_for_on_both_routes() {
    for transport in [Transport::Api, Transport::Auto] {
        let dir = tempfile::tempdir().unwrap();
        let pair = Pair::start(KEY, TEST_FILE_ID, STRIDE, SIZE);
        let bridge = bridge_on(dir.path(), &pair.api.base, transport);
        assert_eq!(open(&bridge, SIZE as u64 - 1).await, Came::TooLarge(SIZE as u64));
        assert_eq!(pair.api_chunk_requests().len(), 0);
        assert_eq!(pair.grant_requests().len(), 0);
        assert_eq!(pair.storage_requests(), 0);
        // At the limit exactly it opens.
        assert_eq!(open(&bridge, SIZE as u64).await, Came::Opened(pair.plain()));
    }
}

fn script_chunk(pair: &Pair, index: u32, script: Vec<ApiScript>) {
    pair.knobs().api_chunks.insert(index, VecDeque::from(script));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pinned_api_route_says_session_ended_gone_and_failed_by_kind() {
    for (status, kind) in [
        (401, OpenFileError::SessionEnded),
        (404, OpenFileError::NotFound),
        // A 403 is the account's access ending (CP2 row 10.3), not a failed download.
        (403, OpenFileError::NoAccess),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let pair = Pair::start(KEY, TEST_FILE_ID, STRIDE, SIZE);
        script_chunk(&pair, 3, vec![ApiScript::Status(status)]);
        let bridge = bridge_on(dir.path(), &pair.api.base, Transport::Api);
        assert_eq!(
            open(&bridge, NO_LIMIT).await,
            Came::Refused(kind),
            "a {status} on a chunk"
        );
    }
    // A chunk that does not authenticate is a failed download, not a state of the session or the connection.
    let dir = tempfile::tempdir().unwrap();
    let pair = Pair::start(KEY, TEST_FILE_ID, STRIDE, SIZE);
    script_chunk(&pair, 2, vec![ApiScript::Tamper]);
    let bridge = bridge_on(dir.path(), &pair.api.base, Transport::Api);
    assert_eq!(open(&bridge, NO_LIMIT).await, Came::Refused(OpenFileError::Failed));
}

/// The connection drops on a chunk, on every one of the route's own tries (they wait 1 s, 2 s and 4 s).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pinned_api_route_says_offline_when_a_chunk_gets_no_answer() {
    let dir = tempfile::tempdir().unwrap();
    let pair = Pair::start(KEY, TEST_FILE_ID, STRIDE, SIZE);
    script_chunk(&pair, 1, vec![ApiScript::HangUp; 4]);
    let bridge = bridge_on(dir.path(), &pair.api.base, Transport::Api);
    assert_eq!(open(&bridge, NO_LIMIT).await, Came::Refused(OpenFileError::Offline));
    // The route did try again before it gave up: the kind is not read from the first blip.
    let tries = pair
        .api_chunk_requests()
        .iter()
        .filter(|seen| seen.path().ends_with("/chunks/1"))
        .count();
    assert_eq!(tries, 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_direct_route_says_session_ended_and_gone_by_kind() {
    for (status, kind) in [(401, OpenFileError::SessionEnded), (404, OpenFileError::NotFound)] {
        let dir = tempfile::tempdir().unwrap();
        let pair = Pair::start(KEY, TEST_FILE_ID, STRIDE, SIZE);
        pair.knobs()
            .grants
            .push_back(GrantScript::Json(status, json!({"error": "scripted"})));
        let bridge = bridge_on(dir.path(), &pair.api.base, Transport::Auto);
        assert_eq!(
            open(&bridge, NO_LIMIT).await,
            Came::Refused(kind),
            "a {status} on a grant"
        );
        assert_eq!(pair.grant_requests().len(), 1, "the direct route was the one asked");
    }
}

/// Storage fails for a chunk: the open still ends with the whole file (the route's own fallback), in memory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_direct_route_falls_back_for_a_chunk_storage_does_not_give() {
    let dir = tempfile::tempdir().unwrap();
    let pair = Pair::start(KEY, TEST_FILE_ID, STRIDE, SIZE);
    pair.knobs()
        .storage
        .insert(4, VecDeque::from(vec![StorageScript::Status(500); 8]));
    let bridge = bridge_on(dir.path(), &pair.api.base, Transport::Auto);
    assert_eq!(open(&bridge, NO_LIMIT).await, Came::Opened(pair.plain()));
    assert!(pair.storage_requests() > 0);
    assert!(
        pinned_chunk_requests(&pair) > 0,
        "the chunk came by the pinned API route"
    );
}

// ── A file whose metadata names no version ──────────────────────────────────────────────────────────

/// A loopback API for ONE file with no `download_version`, whose metadata is the test's own (it may not tell the
/// truth), and whose chunks are `version`'s frames.
fn unpinned_api(version: Version, metadata: Value) -> Mock {
    let file = format!("/api/v1/files/{TEST_FILE_ID}");
    Mock::start(Arc::new(move |req: &Seen| {
        if req.method == "GET" && req.path() == file {
            return Reply::json(200, metadata.clone());
        }
        match req
            .path()
            .strip_prefix(&format!("{file}/chunks/"))
            .and_then(|index| index.parse::<usize>().ok())
            .and_then(|index| version.frames.get(index))
        {
            Some(frame) => Reply::bytes(frame.clone()),
            None => Reply::json(404, json!({"error": "not found"})),
        }
    }))
}

/// The metadata the pair serves for a file with no version, with `edit` applied.
fn unpinned_metadata(version: &Version, edit: impl FnOnce(&mut serde_json::Map<String, Value>)) -> Value {
    let name = beebeeb_core::encrypt::encrypt_name(
        &beebeeb_core::kdf::MasterKey::from_bytes(KEY),
        TEST_FILE_ID,
        "open.bin",
        None,
    )
    .unwrap();
    let mut metadata = json!({
        "id": TEST_FILE_ID, "size_bytes": version.plain.len(), "chunk_count": version.chunk_count(),
        "chunk_size_bytes": version.stride, "name_encrypted": name, "download_version": Value::Null,
    });
    edit(metadata.as_object_mut().unwrap());
    metadata
}

/// A version of `size` bytes in chunks of `stride`. No chunk of it begins with `{`. A chunk's nonce is random, so one frame in 256 would (CI, 2026-12-19: the cap of
/// a binary body read as an envelope's, and the test that wants it given up while it streams was red); the cap is
/// told by a body's first byte (`BodyCap::of`), so the frames here are drawn again until none does. A frame that
/// does begin with `{` has its own test: `a_binary_body_that_begins_with_a_brace_gets_the_envelopes_room`.
fn version_of(stride: u64, size: usize) -> Version {
    loop {
        let version = Version::new(
            &file_key(KEY, TEST_FILE_ID),
            "11111111-2222-4333-8444-555555555555",
            stride,
            content(size, 11),
        );
        if version.frames.iter().all(|frame| frame.first() != Some(&b'{')) {
            return version;
        }
    }
}

fn chunk_requests(api: &Mock) -> usize {
    api.count(|seen| seen.path().contains("/chunks/"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_with_no_version_opens_by_the_api_route_alone_also_where_direct_is_offered() {
    let dir = tempfile::tempdir().unwrap();
    let pair = Pair::start(KEY, TEST_FILE_ID, STRIDE, SIZE);
    pair.knobs().legacy = true;
    // Direct is offered and the transport would take it: with a limit and no manifest it is not used.
    let bridge = bridge_on(dir.path(), &pair.api.base, Transport::Auto);
    assert_eq!(open(&bridge, SIZE as u64).await, Came::Opened(pair.plain()));
    assert_eq!(pair.api_chunk_requests().len(), 11);
    assert_eq!(pinned_chunk_requests(&pair), 0, "no pin was invented");
    assert_eq!(pair.storage_requests(), 0);
    assert_eq!(pair.grant_requests().len(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_no_version_a_stated_or_implied_size_over_the_limit_is_refused_before_a_chunk() {
    let version = version_of(STRIDE, SIZE);
    // Stated.
    let api = unpinned_api(version.clone(), unpinned_metadata(&version, |_| {}));
    let dir = tempfile::tempdir().unwrap();
    let bridge = bridge_on(dir.path(), &api.base, Transport::Auto);
    assert_eq!(open(&bridge, 5_000).await, Came::TooLarge(SIZE as u64));
    assert_eq!(chunk_requests(&api), 0);

    // No size stated: eleven chunks of 1024 are at least ten full ones.
    let api = unpinned_api(
        version.clone(),
        unpinned_metadata(&version, |row| {
            row.remove("size_bytes");
        }),
    );
    let dir = tempfile::tempdir().unwrap();
    let bridge = bridge_on(dir.path(), &api.base, Transport::Auto);
    assert_eq!(open(&bridge, 5_000).await, Came::TooLarge(10 * 1024));
    assert_eq!(chunk_requests(&api), 0);

    // A small size stated, against the chunk count: the larger of the two is what is held to the limit.
    let api = unpinned_api(
        version.clone(),
        unpinned_metadata(&version, |row| {
            row.insert("size_bytes".into(), json!(10));
        }),
    );
    let dir = tempfile::tempdir().unwrap();
    let bridge = bridge_on(dir.path(), &api.base, Transport::Auto);
    assert_eq!(open(&bridge, 5_000).await, Came::TooLarge(10 * 1024));
    assert_eq!(chunk_requests(&api), 0);

    // Neither a size nor a stride, and more chunks than the limit has bytes: every chunk but the last holds one
    // byte at least.
    let api = unpinned_api(
        version.clone(),
        unpinned_metadata(&version, |row| {
            row.remove("size_bytes");
            row.remove("chunk_size_bytes");
            row.insert("chunk_count".into(), json!(u32::MAX));
        }),
    );
    let dir = tempfile::tempdir().unwrap();
    let bridge = bridge_on(dir.path(), &api.base, Transport::Auto);
    assert_eq!(open(&bridge, 5_000).await, Came::TooLarge(u64::from(u32::MAX) - 1));
    assert_eq!(chunk_requests(&api), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_no_version_a_chunk_count_that_is_not_a_count_downloads_nothing() {
    let version = version_of(STRIDE, SIZE);
    for count in [json!(-1), json!(u64::from(u32::MAX) + 1)] {
        let api = unpinned_api(
            version.clone(),
            unpinned_metadata(&version, |row| {
                row.insert("chunk_count".into(), count.clone());
            }),
        );
        let dir = tempfile::tempdir().unwrap();
        let bridge = bridge_on(dir.path(), &api.base, Transport::Auto);
        assert_eq!(
            open(&bridge, NO_LIMIT).await,
            Came::Refused(OpenFileError::Failed),
            "{count}"
        );
        assert_eq!(chunk_requests(&api), 0);
    }
}

/// The metadata understates the file (a size of 10 bytes, no stride): the pre-check passes, and the running total
/// stops the download at the first chunk that passes the limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_no_version_an_understated_size_is_stopped_by_the_running_total() {
    let version = version_of(STRIDE, SIZE);
    let api = unpinned_api(
        version.clone(),
        unpinned_metadata(&version, |row| {
            row.insert("size_bytes".into(), json!(10));
            row.remove("chunk_size_bytes");
        }),
    );
    let dir = tempfile::tempdir().unwrap();
    let bridge = bridge_on(dir.path(), &api.base, Transport::Auto);
    // Two chunks fit (2,048 bytes); the third would pass 3,000 and is dropped before it is added: what is held
    // never passes the limit. No size is claimed for the file.
    assert_eq!(open(&bridge, 3_000).await, Came::OverLimit(2 * 1024, false));
    assert_eq!(chunk_requests(&api), 3, "the other eight chunks were never asked for");
}

/// One chunk far longer than the limit, behind metadata that says 10 bytes: its body is given up while it streams.
/// The answer says the body was given up as it streamed: it was never read whole and nothing of it was decrypted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_no_version_one_oversized_chunk_body_is_given_up_while_it_streams() {
    let version = version_of(400_000, 400_000);
    assert_eq!(version.chunk_count(), 1);
    let api = unpinned_api(
        version.clone(),
        unpinned_metadata(&version, |row| {
            row.insert("size_bytes".into(), json!(10));
            row.remove("chunk_size_bytes");
        }),
    );
    let dir = tempfile::tempdir().unwrap();
    let bridge = bridge_on(dir.path(), &api.base, Transport::Auto);
    assert_eq!(open(&bridge, 1_000).await, Came::OverLimit(0, true));
    assert_eq!(chunk_requests(&api), 1);
    // A binary body just past its own cap (the limit and a chunk's framing) is given up as it streams too: the
    // room an old JSON envelope gets (several times the limit) is not a binary body's.
    assert_eq!(open(&bridge, 200_000).await, Came::OverLimit(0, true));
    assert_eq!(
        open(&bridge, 400_000 - CAPPED_FRAME_ROOM - 1).await,
        Came::OverLimit(0, true)
    );
    // One byte under the file's size, the body is within the binary cap (it has a chunk's framing to spare): it is
    // read and decrypted, and the chunk is dropped before it is added.
    assert_eq!(open(&bridge, 399_999).await, Came::OverLimit(0, false));
    // Under the limit the same file opens: the cap is not a refusal of long chunks.
    assert_eq!(open(&bridge, 400_000).await, Came::Opened(version.plain.clone()));
}

/// The cap is told by a body's first byte: a binary chunk whose random nonce begins with `{` is read like an old
/// envelope and gets the envelope's room, so it is not given up while it streams. It is read, decrypted, and the
/// chunk is dropped before it is added (the plaintext is held to the limit exactly). Nothing past the limit is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_binary_body_that_begins_with_a_brace_gets_the_envelopes_room() {
    const PLAIN: u64 = 200_000;
    let key = file_key(KEY, TEST_FILE_ID);
    let version = loop {
        let version = Version::new(
            &key,
            "11111111-2222-4333-8444-555555555555",
            PLAIN,
            content(PLAIN as usize, 11),
        );
        if version.frames[0].first() == Some(&b'{') {
            break version;
        }
    };
    let api = unpinned_api(
        version.clone(),
        unpinned_metadata(&version, |row| {
            row.insert("size_bytes".into(), json!(10));
            row.remove("chunk_size_bytes");
        }),
    );
    let dir = tempfile::tempdir().unwrap();
    let bridge = bridge_on(dir.path(), &api.base, Transport::Auto);
    // Past the binary cap (limit and framing) yet within four times the limit: read whole, then dropped.
    assert!(version.frames[0].len() as u64 > 100_000 + CAPPED_FRAME_ROOM);
    assert_eq!(open(&bridge, 100_000).await, Came::OverLimit(0, false));
    assert_eq!(open(&bridge, PLAIN).await, Came::Opened(version.plain.clone()));
}

/// The limit and the cap on a chunk's body, for each shape a body of a file with no version can have, each run
/// through the whole open against the loopback API: the binary frame, the old JSON envelope of the same chunk, and
/// a body that begins with `{` and is no envelope. One chunk of 400,000 bytes behind metadata that says 10 bytes,
/// so nothing but the download's own caps bounds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_limit_and_the_cap_hold_for_each_shape_of_a_chunk_body() {
    const PLAIN: u64 = 400_000;
    let binary = version_of(PLAIN, PLAIN as usize);
    assert_eq!(binary.chunk_count(), 1);
    let frame = binary.frames[0].clone();
    // The same chunk as the old envelope writes it: every byte a decimal number.
    let envelope = serde_json::to_vec(
        &json!({ "cipher_suite": "V1Aes256Gcm", "nonce": &frame[..12], "ciphertext": &frame[12..] }),
    )
    .unwrap();
    assert_eq!(
        crate::engine_bridge::content::content_frame(&envelope).unwrap(),
        frame,
        "the envelope reads back as the chunk's own frame"
    );
    assert!(
        envelope.len() as u64 > 3 * PLAIN && envelope.len() as u64 <= 4 * PLAIN + CAPPED_FRAME_ROOM,
        "an envelope is three to four times its chunk: {}",
        envelope.len()
    );
    // A body that begins as a JSON object and is none: as long as the binary frame.
    let mut not_an_envelope = vec![b'{'];
    not_an_envelope.extend(std::iter::repeat_n(0x41u8, frame.len()));

    let serving = |body: Vec<u8>| {
        let mut version = binary.clone();
        version.frames[0] = body;
        let metadata = unpinned_metadata(&version, |row| {
            row.insert("size_bytes".into(), json!(10));
            row.remove("chunk_size_bytes");
        });
        unpinned_api(version, metadata)
    };
    let dir = tempfile::tempdir().unwrap();
    let ask = |api: &Mock, limit: u64| {
        let bridge = bridge_on(dir.path(), &api.base, Transport::Auto);
        async move { open(&bridge, limit).await }
    };
    // What comes of each shape at each limit. `true`: the body was given up while it streamed.
    let given_up = Came::OverLimit(0, true);
    let dropped_after_decrypting = Came::OverLimit(0, false);

    // Binary: held to what is left of the limit and a chunk's framing. Within the limit it opens.
    let api = serving(frame.clone());
    assert_eq!(ask(&api, PLAIN).await, Came::Opened(binary.plain.clone()));
    assert_eq!(ask(&api, PLAIN - 1).await, dropped_after_decrypting);
    assert_eq!(ask(&api, PLAIN - CAPPED_FRAME_ROOM - 1).await, given_up);

    // The old envelope of the same chunk: within the limit it opens (its body is over three times the limit, and
    // is read). One byte under, the chunk it holds is dropped before it is added. At a limit its body does not
    // fit four times over, the body is given up while it streams.
    let api = serving(envelope.clone());
    assert_eq!(ask(&api, PLAIN).await, Came::Opened(binary.plain.clone()));
    assert_eq!(ask(&api, PLAIN - 1).await, dropped_after_decrypting);
    let too_small = (envelope.len() as u64 - CAPPED_FRAME_ROOM) / 4 - 1;
    assert_eq!(ask(&api, too_small).await, given_up);

    // A body that begins with `{` and is no envelope gets the envelope's room and no more: past four times what
    // is left it is given up while it streams; within it, it is read, is not a chunk, and nothing of it is content.
    let api = serving(not_an_envelope.clone());
    let fits_four_times = (not_an_envelope.len() as u64).div_ceil(4);
    assert_eq!(ask(&api, fits_four_times).await, Came::Refused(OpenFileError::Failed));
    assert_eq!(
        ask(&api, (not_an_envelope.len() as u64 - CAPPED_FRAME_ROOM) / 4 - 1).await,
        given_up
    );
    // The same bytes without the leading `{` are held to the binary cap at that limit.
    let api = serving(not_an_envelope[1..].to_vec());
    assert_eq!(ask(&api, fits_four_times).await, given_up);
}

/// A pinned chunk's body breaks off part-way on every try: the connection was lost during the chunks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pinned_api_route_says_offline_when_a_chunk_body_breaks_off() {
    let version = version_of(STRIDE, SIZE);
    let file = format!("/api/v1/files/{TEST_FILE_ID}");
    let mut metadata = unpinned_metadata(&version, |_| {});
    metadata["download_version"] = version.manifest();
    let api = Mock::start(Arc::new(move |req: &Seen| {
        if req.method == "GET" && req.path() == file {
            return Reply::json(200, metadata.clone());
        }
        match req
            .path()
            .strip_prefix(&format!("{file}/chunks/"))
            .and_then(|index| index.parse::<usize>().ok())
        {
            // The headers and 100 bytes arrive, then nothing, then the connection closes.
            Some(2) => Reply::bytes(version.frames[2].clone()).stalling(100, std::time::Duration::from_millis(50)),
            Some(index) => Reply::bytes(version.frames[index].clone()),
            None => Reply::json(404, json!({"error": "not found"})),
        }
    }));
    let dir = tempfile::tempdir().unwrap();
    let bridge = bridge_on(dir.path(), &api.base, Transport::Api);
    assert_eq!(open(&bridge, NO_LIMIT).await, Came::Refused(OpenFileError::Offline));
    assert_eq!(
        api.count(|seen| seen.path().ends_with("/chunks/2")),
        4,
        "after the route's own tries"
    );
}

/// A chunk of a file with no version may be the old JSON envelope, which writes every byte as a number and a comma:
/// the cap on a body leaves room for the plaintext still allowed in that form, and for nothing like the file.
#[test]
fn the_cap_on_a_chunk_body_leaves_room_for_the_old_envelope_of_what_is_still_allowed() {
    const LEFT: usize = 1_000_000;
    // The longest way a byte is written: "255,".
    let envelope =
        serde_json::to_vec(&json!({ "nonce": vec![255u8; 12], "ciphertext": vec![255u8; LEFT + 16] })).unwrap();
    let cap = body_cap(LEFT as u64, 0);
    assert!(
        envelope.len() as u64 <= cap.enveloped,
        "{} > {}",
        envelope.len(),
        cap.enveloped
    );
    // And it is a bound: not twice that envelope.
    assert!(cap.enveloped < 2 * envelope.len() as u64);
    // Only a body that begins as a JSON object gets that room; any other is held to what is left of the limit and
    // a chunk's own framing.
    assert_eq!(cap.raw, LEFT as u64 + CAPPED_FRAME_ROOM);
    assert_eq!(cap.of(Some(b'{')), cap.enveloped);
    for first in [None, Some(0u8), Some(b'['), Some(b' '), Some(0x7c), Some(0xff)] {
        assert_eq!(cap.of(first), cap.raw, "{first:?}");
    }
    // What is held counts against both; at or past the limit only a chunk's own framing is left.
    assert_eq!(body_cap(5_000, 4_000), body_cap(1_000, 0));
    for held in [1_000, 9_000] {
        let none_left = body_cap(1_000, held);
        assert_eq!(
            (none_left.raw, none_left.enveloped),
            (CAPPED_FRAME_ROOM, CAPPED_FRAME_ROOM)
        );
    }
    assert_eq!(body_cap(u64::MAX, 0).enveloped, u64::MAX);
    assert_eq!(body_cap(u64::MAX, 0).raw, u64::MAX);
}
