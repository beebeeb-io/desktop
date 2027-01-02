//! The system calls the portable part needs.
#![allow(unsafe_code)]

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

/// A line in the system log (`log show --predicate 'process == "beebeeb-update-install"'`). Fixed words, codes and numbers
/// only: never a path, a name or an error's text.
pub(crate) fn note(line: &str) {
    if let Ok(line) = CString::new(line) {
        // SAFETY: a constant format that takes one terminated string.
        unsafe { libc::syslog(libc::LOG_NOTICE, c"%s".as_ptr(), line.as_ptr()) };
    }
}

/// Whether this user may write `path` (for a folder: add and remove entries).
pub(crate) fn writable(path: &Path) -> bool {
    // SAFETY: a terminated path, read during the call.
    c_path(path).is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
}

/// Whether `path` is on a volume mounted read-only, as a disk image is.
pub(crate) fn on_read_only_volume(path: &Path) -> bool {
    let Ok(path) = c_path(path) else { return false };
    // SAFETY: `statvfs` is plain data, for which all zero is a value.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a terminated path and a place for the answer, both valid during the call.
    unsafe { libc::statvfs(path.as_ptr(), &raw mut stat) == 0 && stat.f_flag & libc::ST_RDONLY != 0 }
}

pub(crate) fn user() -> u32 {
    // SAFETY: takes nothing.
    unsafe { libc::geteuid() }
}

/// Takes the lock of an open file or folder without waiting; false when another process holds it. The lock lasts as
/// long as any process has this open file.
pub(crate) fn try_lock(file: &File) -> bool {
    // SAFETY: a descriptor this process has open.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// Exchanges two folders of one volume in one step: at every moment both names exist.
#[cfg(target_os = "macos")]
pub(crate) fn exchange(one: &Path, other: &Path) -> io::Result<()> {
    let (one, other) = (c_path(one)?, c_path(other)?);
    // SAFETY: two terminated paths, read during the call.
    if unsafe { libc::renamex_np(one.as_ptr(), other.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
