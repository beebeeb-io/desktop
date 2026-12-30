//! A plaintext file on its way to its place: written under a name of its own in the same folder, as it comes, and
//! renamed over the place once it is whole.
//!
//! Every step is relative to one opened folder, reached from a trusted root without following a link, so nothing
//! that is renamed or planted on the way leads the bytes elsewhere.
//! Must not decide whether the bytes are the right ones: the caller publishes only what it has checked.
//! Tests: `engine_bridge::tests::staged_plain`.

use std::os::fd::AsRawFd;

use sha2::Digest;

use super::*;

/// A file on its way to `dest`, under a name of its own in the same folder, readable by its owner only. It becomes
/// `dest` whole or not at all: dropped before [`Self::publish`], nothing of it is left.
pub(super) struct StagedPlain {
    dir: std::os::fd::OwnedFd,
    leaf: std::ffi::CString,
    temp: std::ffi::CString,
    file: std::fs::File,
    hash: Option<sha2::Sha256>,
    written: u64,
    is_published: bool,
}

impl StagedPlain {
    pub(super) fn create(dest_path: &Path, allowed_roots: &[&Path], is_hashed: bool) -> std::io::Result<Self> {
        use std::path::Component;

        let deny = |m: &'static str| std::io::Error::new(std::io::ErrorKind::PermissionDenied, m);

        let parent = match dest_path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => return Err(deny("hydrate destination has no parent directory")),
        };
        let leaf = dest_path
            .file_name()
            .ok_or_else(|| deny("hydrate destination has no file name"))?;

        // Pick the allowed root that is a lexical prefix of the parent, and the
        // component chain from that root to the parent. This is a pure string
        // operation (no filesystem access), so there is nothing to race here — the
        // openat descent below is the real, atomic enforcement.
        let (root, rel) = allowed_roots
            .iter()
            .find_map(|&root| parent.strip_prefix(root).ok().map(|rel| (root, rel)))
            .ok_or_else(|| deny("hydrate destination is not within an allowed root"))?;

        // Every relative component must be a plain name — reject `.`/`..`/root/prefix
        // (defense in depth; a legit dest built by root.join(rel) never has these).
        let mut components: Vec<&std::ffi::OsStr> = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(c) => components.push(c),
                _ => return Err(deny("hydrate destination has a non-normal path component")),
            }
        }

        // Descend from the trusted root to the immediate parent, one component at a
        // time, entirely via fd-relative opens. Each `OwnedFd` reassignment drops the
        // previous one.
        let mut dir = open_dir_no_follow(root)?;
        for comp in components {
            dir = open_dir_relative_no_follow(dir.as_raw_fd(), comp)?;
        }

        // Refuse (without creating or writing anything) if the leaf currently
        // exists as a symlink.
        let leaf_c = path_to_cstring(leaf)?;
        refuse_link(&dir, &leaf_c)?;

        // Stage under a per-call, randomly-suffixed temp name in the same
        // directory.
        let temp_name = format!(".{}.{}.part", leaf.to_string_lossy(), uuid::Uuid::new_v4());
        let temp_leaf = std::ffi::OsStr::new(&temp_name);
        let temp = path_to_cstring(temp_leaf)?;

        // Create/open the temp leaf relative to the anchored parent fd, refusing a
        // symlink at the leaf itself (it never pre-exists — the name is fresh —
        // but O_NOFOLLOW costs nothing and matches the invariant every other leaf
        // open in this module keeps). From here on a failure drops `staged`, which
        // removes the file.
        let file = std::fs::File::from(create_leaf_relative(dir.as_raw_fd(), temp_leaf)?);
        let staged = Self {
            dir,
            leaf: leaf_c,
            temp,
            file,
            hash: is_hashed.then(sha2::Sha256::new),
            written: 0,
            is_published: false,
        };
        // Force owner-only perms on the fd unconditionally (before any plaintext is written).
        // SAFETY: `staged.file` is a live fd this value owns.
        if unsafe { libc::fchmod(staged.file.as_raw_fd(), 0o600 as libc::mode_t) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(staged)
    }

    /// The rest of `reader`, for a copy that is on this computer already.
    pub(super) fn copy_from(&mut self, reader: &mut dyn std::io::Read) -> std::io::Result<u64> {
        std::io::copy(reader, self)
    }

    /// `place_unchanged` is asked last, right before the rename. The size, and the SHA-256 in hex when it was asked for.
    pub(super) fn publish(
        mut self,
        place_unchanged: &mut dyn FnMut() -> bool,
    ) -> std::io::Result<(u64, Option<String>)> {
        // Once more: the download took time.
        refuse_link(&self.dir, &self.leaf)?;

        // The copy is on disk before the last look names the place: an error here is the copy's error, and nothing is renamed.
        // On a Mac in that order only, without emptying the whole drive's cache for every file and thumbnail Finder asks for.
        crate::staged_payload::flush_file(&self.file)?;

        // Task 2523 (review P2-1): the last look, after the whole copy is written and right before the place is replaced.
        if !place_unchanged() {
            return Err(std::io::Error::other(PlaceChangedBeforeReplace));
        }

        // Atomically publish: same `dir` for both sides, so this is anchored to
        // the already-validated directory inode, not a fresh path resolution.
        // SAFETY: both name arguments are NUL-terminated `CString`s alive for this
        // call; `dir` is a live, already-validated directory fd.
        let rc = unsafe {
            libc::renameat(
                self.dir.as_raw_fd(),
                self.temp.as_ptr(),
                self.dir.as_raw_fd(),
                self.leaf.as_ptr(),
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        self.is_published = true;
        let hash = self.hash.take().map(|hash| format!("{:x}", hash.finalize()));
        Ok((self.written, hash))
    }
}

impl crate::direct_download::PlainOut for StagedPlain {
    fn restart(&mut self) -> std::io::Result<()> {
        use std::io::{Seek, SeekFrom};
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.written = 0;
        if let Some(hash) = self.hash.as_mut() {
            *hash = sha2::Sha256::new();
        }
        Ok(())
    }

    /// Straight to the file, with no buffer between: that would keep plaintext nobody wipes.
    fn put(&mut self, plaintext: &[u8]) -> std::io::Result<()> {
        std::io::Write::write_all(&mut self.file, plaintext)?;
        self.written += plaintext.len() as u64;
        if let Some(hash) = self.hash.as_mut() {
            hash.update(plaintext);
        }
        Ok(())
    }

    fn held(&self) -> u64 {
        self.written
    }
}

/// What [`StagedPlain::copy_from`] copies through, so its bytes are counted and hashed like any other.
impl std::io::Write for StagedPlain {
    fn write(&mut self, plaintext: &[u8]) -> std::io::Result<usize> {
        crate::direct_download::PlainOut::put(self, plaintext)?;
        Ok(plaintext.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.file)
    }
}

impl Drop for StagedPlain {
    fn drop(&mut self) {
        if !self.is_published {
            // SAFETY: `dir` is still live (fields drop after this body); `temp` is NUL-terminated and owned.
            // Best-effort — the error is ignored, like every other cleanup-on-failure path in this module.
            let _ = unsafe { libc::unlinkat(self.dir.as_raw_fd(), self.temp.as_ptr(), 0) };
        }
    }
}

/// Fails (`ELOOP`) when `leaf` in `dir` is a symlink, by a read-only probe open with `O_NOFOLLOW`. No entry there (the
/// common, fresh-hydrate case) is fine, and so is a regular file: the rename replaces it atomically.
fn refuse_link(dir: &std::os::fd::OwnedFd, leaf: &std::ffi::CStr) -> std::io::Result<()> {
    // SAFETY: `dir` is a live, already-validated directory fd; `leaf` is
    // NUL-terminated. We only inspect the syscall's return value / errno.
    let probe = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            leaf.as_ptr(),
            libc::O_NOFOLLOW | libc::O_RDONLY | libc::O_CLOEXEC,
        )
    };
    if probe < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) {
            return Err(err);
        }
    } else {
        // SAFETY: `probe` is a valid fd just returned by the openat above.
        unsafe { libc::close(probe) };
    }
    Ok(())
}
