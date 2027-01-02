//! M12: what an upload remembers of the file it read, for the check that notices a change keeping size and modified
//! time (`change_check`): the file's change time before the first byte and the SHA-256 of the bytes sent, taken from
//! the upload's own read (no second one). Windows only; elsewhere nothing is read, hashed or recorded.

use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

/// The change time of the file at `path`, through a handle that reads attributes only and follows no link. `None`: not
/// Windows, not readable, or a file system that keeps none (FAT and exFAT answer 0).
#[cfg(target_os = "windows")]
pub fn change_time(path: &Path) -> Option<i64> {
    crate::watcher::change_time_of(path).filter(|ticks| *ticks != 0)
}

#[cfg(not(target_os = "windows"))]
pub fn change_time(_path: &Path) -> Option<i64> {
    None
}

type Digested = (Sha256, u64);

/// The bytes read so far through a [`DigestingReader`].
pub struct ReadDigest(Option<Arc<Mutex<Digested>>>);

impl ReadDigest {
    /// The digest of what was read, when that is exactly `size` bytes.
    pub fn of_exactly(&self, size: u64) -> Option<[u8; 32]> {
        let read = self.0.as_ref()?.lock().ok()?;
        (read.1 == size).then(|| read.0.clone().finalize().into())
    }
}

/// A reader that digests what passes through it (on Windows; elsewhere it only passes it on).
pub struct DigestingReader<R> {
    inner: R,
    read: Option<Arc<Mutex<Digested>>>,
}

impl<R> DigestingReader<R> {
    pub fn new(inner: R) -> (Self, ReadDigest) {
        let read = cfg!(target_os = "windows").then(|| Arc::new(Mutex::new((Sha256::new(), 0))));
        let digest = ReadDigest(read.clone());
        (Self { inner, read }, digest)
    }
}

impl<R: Read> Read for DigestingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if let Some(read) = &self.read
            && let Ok(mut read) = read.lock()
        {
            read.0.update(&buf[..n]);
            read.1 += n as u64;
        }
        Ok(n)
    }
}
