//! dm-214: a File Provider modify with the file's own bytes uploads no new version.

use super::*;

const ID: &str = "3f073819-c91c-50d0-9651-c7580d996a29";

fn sha(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

fn modify(bridge: &EngineBridge, dir: &Path, bytes: &[u8]) -> FpWrite {
    let contents = dir.join(format!("save-{}.txt", uuid::Uuid::new_v4()));
    std::fs::write(&contents, bytes).unwrap();
    bridge
        .queue_file_provider_modify(finder_file_target(Some(ID), "notes.txt", &contents, Some(held_content_version(bridge, ID))))
        .unwrap()
}

fn agreed(bridge: &EngineBridge, bytes: &[u8]) {
    // What a hydrate records once the bytes are written (`record_local_baseline`).
    bridge.db.record_local_baseline(ID, 1, &sha(bytes)).unwrap();
}

fn versions(server: &VersionedServerMock) -> usize {
    server.state.lock().unwrap().files[ID].versions.len()
}

#[tokio::test]
async fn identical_bytes_with_a_new_mtime_queue_no_upload() {
    let dir = tempfile::tempdir().unwrap();
    let key = [31u8; 32];
    let server = VersionedServerMock::start();
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), key);
    seed_uploaded_row(&bridge, &server, ID);
    agreed(&bridge, b"kept bytes");
    let before = versions(&server);
    let out = modify(&bridge, dir.path(), b"kept bytes");
    assert!(matches!(
        out.outcome,
        FinderWriteOutcome::Queued {
            ignored: false,
            file_id: Some(_),
            ..
        }
    ));
    assert!(!bridge.db.has_finder_write(ID).unwrap(), "no write queued");
    assert_eq!(bridge.db.get_file(ID).unwrap().unwrap().status, FileStatus::Local);
    drain_upload_queue(&bridge, dir.path()).await;
    assert_eq!(versions(&server), before, "no new server version");
}

#[tokio::test]
async fn one_changed_byte_uploads_and_records_the_new_agreed_hash() {
    let dir = tempfile::tempdir().unwrap();
    let key = [32u8; 32];
    let server = VersionedServerMock::start();
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), key);
    seed_uploaded_row(&bridge, &server, ID);
    agreed(&bridge, b"kept bytes");
    let before = versions(&server);
    modify(&bridge, dir.path(), b"kept bytez");
    assert!(bridge.db.has_finder_write(ID).unwrap(), "the write is queued");
    drain_upload_queue(&bridge, dir.path()).await;
    assert_eq!(versions(&server), before + 1);
    // macOS: the landing records the sent hash (a Linux/Windows write-keyed save leaves the place's agreed content alone).
    if cfg!(target_os = "macos") {
        let contract = bridge.db.get_file_contract_state(ID).unwrap().unwrap();
        assert_eq!(contract.local_hash, Some(sha(b"kept bytez")), "the landing stored the hash");
        assert_eq!(contract.local_base_version, contract.current_version);
        modify(&bridge, dir.path(), b"kept bytez");
        assert!(!bridge.db.has_finder_write(ID).unwrap());
        modify(&bridge, dir.path(), b"kept bytes");
        assert!(bridge.db.has_finder_write(ID).unwrap());
    }
}

#[tokio::test]
async fn a_queued_write_is_never_skipped_by_a_revert() {
    let dir = tempfile::tempdir().unwrap();
    let server = VersionedServerMock::start();
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [33u8; 32]);
    seed_uploaded_row(&bridge, &server, ID);
    agreed(&bridge, b"kept bytes");
    modify(&bridge, dir.path(), b"edit one");
    // Back to the server's bytes while the edit is still queued: the edit must not be the last word.
    modify(&bridge, dir.path(), b"kept bytes");
    drain_upload_queue(&bridge, dir.path()).await;
    let state = server.state.lock().unwrap();
    assert!(state.files[ID].versions.len() >= 3, "both saves were sent, in order");
}

#[tokio::test]
async fn without_a_stored_hash_the_cached_copy_is_compared() {
    let dir = tempfile::tempdir().unwrap();
    let server = VersionedServerMock::start();
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [34u8; 32]);
    seed_uploaded_row(&bridge, &server, ID);
    // No hash, no cached copy: uploaded as today.
    modify(&bridge, dir.path(), b"kept bytes");
    assert!(bridge.db.has_finder_write(ID).unwrap());
    drain_upload_queue(&bridge, dir.path()).await;
    bridge.db.record_local_baseline(ID, 1, "x").unwrap();
    bridge.db.mark_content_unknown(ID).unwrap();
    let cache = dir.path().join("cache-copy");
    std::fs::write(&cache, b"cached bytes").unwrap();
    bridge.db.mark_cached(ID, &cache.to_string_lossy(), 12, 1).unwrap();
    let before = versions(&server);
    modify(&bridge, dir.path(), b"cached bytes");
    assert!(!bridge.db.has_finder_write(ID).unwrap(), "same as the cached copy");
    modify(&bridge, dir.path(), b"cached bytez");
    assert!(bridge.db.has_finder_write(ID).unwrap());
    drain_upload_queue(&bridge, dir.path()).await;
    assert_eq!(versions(&server), before + 1);
}

/// A reader that yields `total` zero bytes and records the largest buffer it was asked to fill.
struct Zeros {
    left: u64,
    biggest: usize,
}

impl std::io::Read for Zeros {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.biggest = self.biggest.max(buf.len());
        let n = (buf.len() as u64).min(self.left) as usize;
        buf[..n].fill(0);
        self.left -= n as u64;
        Ok(n)
    }
}

#[test]
fn a_400_mb_file_is_hashed_streamed() {
    let total = 400u64 * 1024 * 1024;
    let mut reader = Zeros {
        left: total,
        biggest: 0,
    };
    let streamed = super::super::finder_edit::sha256_streamed(&mut reader).unwrap();
    assert_eq!(reader.left, 0, "all of it was read");
    assert!(
        reader.biggest <= super::super::finder_edit::STREAM_HASH_CHUNK,
        "never a buffer of the whole file: {}",
        reader.biggest
    );
    // Same digest as hashing the file the one-shot way, on a small zero file.
    let small = vec![0u8; 3 * 1024 * 1024 + 7];
    let mut cursor = std::io::Cursor::new(small.clone());
    assert_eq!(
        super::super::finder_edit::sha256_streamed(&mut cursor).unwrap(),
        sha(&small)
    );
    assert_eq!(streamed.len(), 64);
}
