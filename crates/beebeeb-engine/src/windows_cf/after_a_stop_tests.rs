//! A file cut short and the staged copy of its save, as plain files in a temp folder: no sync root is needed, since the
//! end is written through an ordinary handle.
use super::*;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// Two pages and a partial third one.
const SIZE: usize = 10_000;

/// Bytes without a zero among them.
fn saved(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i as u8).wrapping_mul(31) | 1).collect()
}

/// `bytes` with zeros from `from` on.
fn cut(bytes: &[u8], from: usize) -> Vec<u8> {
    let mut cut = bytes.to_vec();
    cut[from..].fill(0);
    cut
}

fn sha(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

fn saved_at() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

fn write_at(path: &Path, bytes: &[u8], time: SystemTime) {
    std::fs::write(path, bytes).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

struct Pair {
    here: PathBuf,
    staged: PathBuf,
    _temp: tempfile::TempDir,
}

impl Pair {
    /// The file in its place and the staged copy, both with the time of one save.
    fn new(here: &[u8], staged: &[u8]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let pair = Self {
            here: temp.path().join("here"),
            staged: temp.path().join("staged"),
            _temp: temp,
        };
        write_at(&pair.here, here, saved_at());
        write_at(&pair.staged, staged, saved_at());
        pair
    }

    fn give(&self, hash: &str) -> End {
        give_end_back("f", &self.here, &self.staged, hash)
    }

    fn bytes(&self) -> Vec<u8> {
        std::fs::read(&self.here).unwrap()
    }
}

#[test]
fn a_file_cut_short_has_its_bytes_and_its_time_again() {
    for (size, from) in [(SIZE, 4096), (SIZE, 0), (8192, 4096), (8192, 0)] {
        let good = saved(size);
        let pair = Pair::new(&cut(&good, from), &good);
        let key = poison::content_key(&pair.here);
        assert!(key.is_some());
        assert_eq!(pair.give(&sha(&good)), End::Written, "{size} bytes, zeros from {from}");
        assert_eq!(pair.bytes(), good, "{size} bytes, zeros from {from}");
        assert_eq!(poison::content_key(&pair.here), key, "its time and size stay");
        assert_eq!(pair.give(&sha(&good)), End::Fine("has_its_end"), "once is enough");
    }
}

#[test]
fn other_bytes_stay() {
    let good = saved(SIZE);
    let mut other = cut(&good, 8192);
    other[100] ^= 0x80;
    let pair = Pair::new(&other, &good);
    assert_eq!(pair.give(&sha(&good)), End::Fine("other_bytes"));
    assert_eq!(pair.bytes(), other);
}

#[test]
fn a_file_written_since_stays() {
    let good = saved(SIZE);
    let broken = cut(&good, 4096);
    let pair = Pair::new(&broken, &good);
    write_at(&pair.here, &broken, saved_at() + Duration::from_secs(5));
    assert_eq!(pair.give(&sha(&good)), End::Fine("other_file"));
    assert_eq!(pair.bytes(), broken);
}

#[test]
fn a_damaged_copy_gives_nothing() {
    let good = saved(SIZE);
    let broken = cut(&good, 4096);
    let pair = Pair::new(&broken, &good);
    assert_eq!(pair.give(&sha(b"another copy")), End::Fine("copy_damaged"));
    assert_eq!(pair.bytes(), broken);
}

#[test]
fn a_file_that_ends_in_zeros_stays() {
    let zeros = cut(&saved(8192), 4096);
    let pair = Pair::new(&zeros, &zeros);
    assert_eq!(pair.give(&sha(&zeros)), End::Fine("ends_in_zeros"));
    assert_eq!(pair.bytes(), zeros);
}

#[test]
fn a_save_that_ends_in_zeros_has_what_was_lost_before_them_again() {
    let good = cut(&saved(12_288), 8192);
    let pair = Pair::new(&cut(&good, 4096), &good);
    assert_eq!(pair.give(&sha(&good)), End::Written);
    assert_eq!(pair.bytes(), good);
    assert_eq!(pair.give(&sha(&good)), End::Fine("ends_in_zeros"));
}

#[test]
fn a_file_in_use_is_left_for_later() {
    let good = saved(SIZE);
    let broken = cut(&good, 4096);
    let pair = Pair::new(&broken, &good);
    let held = std::fs::File::open(&pair.here).unwrap();
    assert_eq!(pair.give(&sha(&good)), End::Later("in_use"));
    drop(held);
    assert_eq!(pair.bytes(), broken);
    assert_eq!(pair.give(&sha(&good)), End::Written);
}
