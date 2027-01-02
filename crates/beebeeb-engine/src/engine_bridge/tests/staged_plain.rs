//! A download written to disk as it comes: whole at its place, or nothing of it.

use super::*;
use crate::direct_download::PlainOut;
use crate::engine_bridge::staged_plain::StagedPlain;

/// An online-only file of `chunks`, its mock server, and a place for it that is not its own in the sync folder.
struct Fetch {
    server: IpcHydrationMock,
    bridge: EngineBridge,
    /// The allowed root of the fetch, with nothing in it.
    out: tempfile::TempDir,
    dest: PathBuf,
    _state: tempfile::TempDir,
}

fn fetch(chunks: Vec<Vec<u8>>, chunk_delay: Duration) -> Fetch {
    let state = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let master_key = [9u8; 32];
    let size: usize = chunks.iter().map(Vec::len).sum();
    let server =
        IpcHydrationMock::start_with_chunk_delay(hydration_test_key(master_key, TEST_FILE_ID), chunks, chunk_delay);
    let bridge = test_bridge_with_api(&state.path().join("state.db"), server.base_url.clone(), master_key);
    seed_bridge_row(
        &bridge,
        TEST_FILE_ID,
        "/film.bin",
        None,
        FileStatus::CloudOnly,
        size as i64,
    );
    let dest = out.path().join("handed-over.bin");
    Fetch {
        server,
        bridge,
        out,
        dest,
        _state: state,
    }
}

fn names_in(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

fn status_of(bridge: &EngineBridge) -> FileStatus {
    bridge.db.get_file(TEST_FILE_ID).unwrap().unwrap().status
}

#[test]
fn a_file_of_three_pieces_lands_whole_and_for_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let f = fetch(vec![vec![b'a'; 10], vec![b'b'; 10], vec![b'c'; 7]], Duration::ZERO);

    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(f.bridge.hydrate_file(TEST_FILE_ID, &f.dest, &[f.out.path()]))
        .unwrap();

    assert_eq!(std::fs::read(&f.dest).unwrap(), b"aaaaaaaaaabbbbbbbbbbccccccc");
    assert_eq!(std::fs::metadata(&f.dest).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(
        names_in(f.out.path()),
        ["handed-over.bin"],
        "nothing else is left there"
    );
    assert_eq!(status_of(&f.bridge), FileStatus::Local);
    f.server.stop_and_count();
}

#[test]
fn a_line_that_goes_in_the_middle_leaves_nothing() {
    let f = fetch(vec![vec![b'x'; 10]; 8], Duration::from_millis(100));
    let stop = f.server.stop.clone();
    let progress = move |done: u64, _total: u64| {
        if done > 0 {
            stop.store(true, Ordering::Relaxed);
        }
    };

    let result = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(
            f.bridge
                .hydrate_file_with_progress(TEST_FILE_ID, &f.dest, &[f.out.path()], Some(&progress)),
        );

    assert!(result.is_err(), "the server went away before the last piece");
    assert!(names_in(f.out.path()).is_empty(), "neither the file nor a part of it");
    assert_eq!(status_of(&f.bridge), FileStatus::Error);
    f.server.stop_and_count();
}

#[test]
fn a_fetch_given_up_after_its_first_piece_leaves_nothing() {
    let f = fetch(vec![vec![b'x'; 10]; 8], Duration::from_millis(100));
    let first_piece = Arc::new(tokio::sync::Notify::new());
    let ring = first_piece.clone();
    let (place, file) = (f.out.path().to_path_buf(), f.dest.clone());
    // Looked at from inside the fetch: `select!` has dropped it by the time an arm of it runs.
    let progress = move |done: u64, _total: u64| {
        if done > 0 {
            assert_eq!(names_in(&place).len(), 1, "the part is there while the fetch runs");
            assert!(!file.exists(), "and not under the name of the file");
            ring.notify_one();
        }
    };

    let roots = [f.out.path()];
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        tokio::select! {
            result = f.bridge.hydrate_file_with_progress(TEST_FILE_ID, &f.dest, &roots, Some(&progress)) => {
                panic!("the fetch must still be running, got {result:?}");
            }
            () = first_piece.notified() => {}
        }
    });

    assert!(names_in(f.out.path()).is_empty(), "neither the file nor a part of it");
    assert_eq!(status_of(&f.bridge), FileStatus::CloudOnly);
    f.server.stop_and_count();
}

#[test]
fn a_restart_keeps_the_second_bytes_only() {
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("twice.bin");
    let mut staged = StagedPlain::create(&dest, &[out.path()], true).unwrap();
    staged.put(b"the first and longer attempt").unwrap();
    staged.restart().unwrap();
    assert_eq!(staged.held(), 0);
    staged.put(b"the ").unwrap();
    staged.put(b"second").unwrap();
    assert_eq!(staged.held(), 10);

    let (size, hash) = staged.publish(&mut || true).unwrap();

    assert_eq!(std::fs::read(&dest).unwrap(), b"the second");
    assert_eq!(size, 10);
    assert_eq!(hash, Some(sha256_hex(b"the second")));
    assert_eq!(names_in(out.path()), ["twice.bin"]);
}

#[test]
fn a_link_put_at_the_place_meanwhile_is_refused() {
    let out = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("target.txt");
    std::fs::write(&target, b"as it was").unwrap();
    let dest = out.path().join("file.bin");
    let mut staged = StagedPlain::create(&dest, &[out.path()], false).unwrap();
    staged.put(b"new bytes").unwrap();
    std::os::unix::fs::symlink(&target, &dest).unwrap();

    assert!(staged.publish(&mut || true).is_err());

    assert_eq!(std::fs::read(&target).unwrap(), b"as it was");
    assert!(
        std::fs::symlink_metadata(&dest).unwrap().is_symlink(),
        "the link is left"
    );
    assert_eq!(names_in(out.path()), ["file.bin"], "and the part is gone");
}
