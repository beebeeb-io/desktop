//! `.beebeeb-sync.lock` — mutual exclusion between sync agents.
//!
//! Two Beebeeb agents can be active on a single user's machine at the
//! same time:
//!
//! - The desktop daemon (this binary), which runs continuously and
//!   syncs a single root folder
//! - The CLI's `bb watch`, which can be invoked from a terminal against
//!   any folder
//!
//! If both pointed at the same folder, the loopback registries are
//! process-local and they would echo each other's writes indefinitely.
//! The fix is a small advisory lock in Beebeeb's app-local state directory:
//! the first agent to start writes `.beebeeb-sync.lock` containing its
//! `{pid, agent, hostname, started_at}`. The second agent reads the file,
//! checks if the recorded pid is still alive, and either:
//!
//! - aborts with a clear "already running as <agent>" message, or
//! - overwrites the lock if the pid is dead (crash recovery)
//!
//! On graceful shutdown the lock file is deleted via the `Drop` impl.
//! After a hard kill, the next start sees a dead pid and recovers.
//!
//! The CLI repo carries a parallel implementation that follows the
//! same file format — this is by design (spec 030 §3 explicitly
//! permits duplication over a shared crate for ~80 LOC).
//!
//! ## Liveness check
//!
//! - **Unix:** `libc::kill(pid, 0)` — returns success if the process
//!   exists (even if owned by another user, in which case errno is
//!   `EPERM`, not `ESRCH`).
//! - **Windows:** `OpenProcess` + `GetExitCodeProcess`. A lock that does
//!   not parse (0.8.x wrote it in place) is held only while another
//!   Beebeeb program runs.

use std::fs;
use std::path::PathBuf;
use std::process;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// On-disk JSON shape. Stable across releases — both the desktop and
/// the CLI must serialize/deserialize the same field names.
#[derive(Debug, Serialize, Deserialize)]
struct LockContents {
    pid: u32,
    agent: String,
    hostname: String,
    started_at: DateTime<Utc>,
}

/// Owned guard: deletes the lock file when dropped. Construct via
/// [`LockFile::acquire`].
pub struct LockFile {
    path: PathBuf,
}

impl LockFile {
    /// Try to claim `.beebeeb-sync.lock` inside the app-local state dir for
    /// `agent`. Returns:
    ///
    /// - `Ok(LockFile)` if no lock existed, or the prior holder is
    ///   dead and we successfully overwrote.
    /// - `Err(...)` if the prior holder is still alive — message
    ///   includes the recorded agent and pid so the operator can
    ///   identify the conflict.
    pub fn acquire(identity: &'static crate::identity::EngineIdentity, agent: &str) -> Result<Self, String> {
        let state_dir = crate::state_paths::beebeeb_state_dir_for(identity)?;
        fs::create_dir_all(&state_dir).map_err(|e| format!("create lock dir {}: {e}", state_dir.display()))?;
        Self::acquire_at(state_dir.join(crate::state_paths::LOCK_FILENAME), agent)
    }

    /// [`LockFile::acquire`] on an explicit lock path.
    fn acquire_at(path: PathBuf, agent: &str) -> Result<Self, String> {
        // If a prior lock exists, decide whether to break it.
        if path.exists() {
            let raw = read_settled(&path).map_err(|e| format!("read existing lock {}: {e}", path.display()))?;
            match serde_json::from_str::<LockContents>(&raw) {
                // An empty or all-NUL lock is a write cut short by a crash or power loss: nobody holds it.
                Err(_) if is_blank(&raw) => {
                    tracing::warn!("empty .beebeeb-sync.lock found (interrupted write); overwriting");
                }
                Ok(prior) => {
                    // A lock naming THIS process is the app's own, left by a forced stop (the engine task was
                    // aborted before its guard dropped): reclaim it. Another live pid still holds it.
                    if prior.pid != process::id() && pid_alive(prior.pid) {
                        return Err(format!(
                            "another Beebeeb agent is already syncing this folder: \
                             {agent_name} (pid {pid} on {host}, since {since})",
                            agent_name = prior.agent,
                            pid = prior.pid,
                            host = prior.hostname,
                            since = prior.started_at.to_rfc3339(),
                        ));
                    }
                    // Stale lock from a dead pid — recover.
                    tracing::warn!(
                        prior_pid = prior.pid,
                        prior_agent = prior.agent,
                        "stale .beebeeb-sync.lock found; previous agent crashed — overwriting"
                    );
                }
                // 0.8.x wrote its lock in place, so a power cut can leave half of one. Nobody holds it when no
                // Beebeeb program runs.
                Err(_) if !damaged_lock_is_held() => {
                    tracing::warn!("damaged .beebeeb-sync.lock found and no other agent runs; overwriting");
                }
                Err(e) => {
                    // We cannot tell who holds an unreadable lock, so it is held, not free: refuse and say so.
                    return Err(format!(
                        "the sync lock file {} exists but cannot be read ({e}); treating it as held. \
                         If no other Beebeeb agent is running, delete it and start again",
                        path.display()
                    ));
                }
            }
        }

        let contents = LockContents {
            pid: process::id(),
            agent: agent.to_string(),
            hostname: hostname_or_unknown(),
            started_at: Utc::now(),
        };
        let json = serde_json::to_string_pretty(&contents).map_err(|e| format!("serialize lock: {e}"))?;
        // Write a temp file and rename it over, so a crash never leaves a truncated lock.
        let tmp = path.with_extension("lock.tmp");
        fs::write(&tmp, json).map_err(|e| format!("write lock {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &path).map_err(|e| format!("write lock {}: {e}", path.display()))?;

        Ok(Self { path })
    }
}

/// Whether [`LockFile::acquire`] would refuse now: the lock in `state_dir` names a live process, or it is there,
/// cannot be read and may be somebody's ([`damaged_lock_is_held`]). Reads only: it never writes and never breaks a stale lock (`sync_root_port`, step 4 of a start).
pub fn held_by_a_live_process(state_dir: &std::path::Path) -> bool {
    match read_settled(&state_dir.join(crate::state_paths::LOCK_FILENAME)) {
        // An unparseable lock is held where `acquire` refuses it; a lock naming this process is our own, not held.
        Ok(raw) => serde_json::from_str::<LockContents>(&raw).map_or_else(
            |_| !is_blank(&raw) && damaged_lock_is_held(),
            |prior| prior.pid != process::id() && pid_alive(prior.pid),
        ),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// The lock's text, read again for a moment while it does not parse: an older program writes it in place, so a read
/// can fall in the middle of that write. Bytes that are no text are damage too, not a file that cannot be read.
fn read_settled(path: &std::path::Path) -> std::io::Result<String> {
    let mut tries = 0;
    loop {
        let raw = String::from_utf8_lossy(&fs::read(path)?).into_owned();
        tries += 1;
        if tries == 4 || is_blank(&raw) || serde_json::from_str::<LockContents>(&raw).is_ok() {
            return Ok(raw);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Whether a lock that does not parse may still be somebody's. Windows: only while another process of this app's own
/// program name (the 0.8.x app had the same one), or `bb`, runs for this user. Elsewhere nothing can tell: held.
#[cfg(not(windows))]
fn damaged_lock_is_held() -> bool {
    true
}

#[cfg(windows)]
fn damaged_lock_is_held() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };

    let Some(own) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_name().map(|name| name.to_string_lossy().into_owned()))
    else {
        return true;
    };
    // SAFETY: the snapshot handle is ours and closed below; `entry` is a stack local with its size set, as the calls
    // ask, and they write into it only.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return true;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let first = Process32FirstW(snapshot, &mut entry);
        let mut held = first.is_err();
        let mut more = first.is_ok();
        while more && !held {
            let end = entry.szExeFile.iter().position(|unit| *unit == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
            // `pid_alive` also leaves out another person's process: this one may not open it.
            held = entry.th32ProcessID != process::id()
                && (name.eq_ignore_ascii_case(&own) || name.eq_ignore_ascii_case("bb.exe"))
                && pid_alive(entry.th32ProcessID);
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        held
    }
}

/// Empty or all-NUL content: what a lock write cut short by a crash leaves behind.
fn is_blank(raw: &str) -> bool {
    raw.chars().all(|c| c.is_whitespace() || c == '\0')
}

impl Drop for LockFile {
    fn drop(&mut self) {
        // Best-effort: a failed delete just leaves a stale lock that
        // the next start recovers from.
        if let Err(e) = fs::remove_file(&self.path) {
            tracing::warn!(
                error = %e,
                path = %self.path.display(),
                "failed to delete sync lock file on shutdown"
            );
        }
    }
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    // SAFETY: `kill(pid, 0)` is safe — it sends no signal, only
    // checks deliverability. Returns 0 if the process exists.
    // ESRCH (3) means no such process; EPERM (1) means it exists
    // but we don't own it (still alive for our purposes).
    let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if r == 0 {
        return true;
    }
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    errno == libc::EPERM
}

#[cfg(not(unix))]
fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: `OpenProcess` returns either a valid handle or an error; we
    // only touch the handle after a successful open, and always close it
    // before returning. `GetExitCodeProcess` writes a single u32 into a
    // stack local we own. No pointers escape this function.
    unsafe {
        // PROCESS_QUERY_LIMITED_INFORMATION is the least-privileged right
        // that still lets us read the exit code, and (unlike
        // PROCESS_QUERY_INFORMATION) succeeds across integrity levels —
        // important since a CLI `bb watch` and the desktop daemon may run
        // at different elevations.
        let handle = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            // Open failed: the process is gone (ERROR_INVALID_PARAMETER) or
            // we can't touch it. Either way we can't prove it's alive — and
            // the dominant cause after a crash is "pid no longer exists", so
            // treat the lock as breakable. Worst case (access-denied on a
            // live foreign-user pid) we re-acquire and the on-disk format's
            // single-writer assumption is already per-user.
            Err(_) => return false,
        };

        let mut exit_code: u32 = 0;
        let alive = match GetExitCodeProcess(handle, &mut exit_code) {
            // A still-running process reports STILL_ACTIVE (259). Any other
            // exit code means it has terminated — the lock is stale.
            Ok(()) => exit_code == STILL_ACTIVE.0 as u32,
            // If we can't read the exit code, fall back to "exists" — the
            // handle opened, so the pid is at least valid right now.
            Err(_) => true,
        };

        let _ = CloseHandle(handle);
        alive
    }
}

fn hostname_or_unknown() -> String {
    hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }
    fn lock_path(d: &tempfile::TempDir) -> PathBuf {
        d.path().join(crate::state_paths::LOCK_FILENAME)
    }
    fn write_lock(path: &std::path::Path, pid: u32) {
        let c = LockContents {
            pid,
            agent: "x".into(),
            hostname: "h".into(),
            started_at: Utc::now(),
        };
        fs::write(path, serde_json::to_string(&c).unwrap()).unwrap();
    }

    #[test]
    fn empty_or_nul_lock_is_stale_and_replaced_atomically() {
        for junk in ["", "\0\0\0"] {
            let d = dir();
            fs::write(lock_path(&d), junk).unwrap();
            assert!(!held_by_a_live_process(d.path()));
            let lock = LockFile::acquire_at(lock_path(&d), "desktop").expect("blank lock is stale");
            assert!(serde_json::from_str::<LockContents>(&fs::read_to_string(lock_path(&d)).unwrap()).is_ok());
            assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1, "no temp file left");
            drop(lock);
        }
    }

    /// Windows asks which programs run instead (`damaged_lock_is_held`).
    #[cfg(not(windows))]
    #[test]
    fn unparseable_lock_is_held_and_acquire_says_so() {
        let d = dir();
        fs::write(lock_path(&d), "{ not json").unwrap();
        assert!(held_by_a_live_process(d.path()));
        let err = LockFile::acquire_at(lock_path(&d), "desktop")
            .err()
            .expect("must refuse");
        assert!(err.contains("cannot be read") && err.contains("held"), "{err}");
        assert_eq!(
            fs::read_to_string(lock_path(&d)).unwrap(),
            "{ not json",
            "left untouched"
        );
    }

    #[test]
    fn own_lock_left_by_a_forced_stop_is_reclaimed() {
        let d = dir();
        write_lock(&lock_path(&d), process::id());
        assert!(!held_by_a_live_process(d.path()));
        let g = LockFile::acquire_at(lock_path(&d), "desktop").expect("own stale lock reclaimed");
        drop(g);
        assert!(!lock_path(&d).exists());
    }

    #[test]
    fn missing_lock_is_free() {
        let d = dir();
        assert!(!held_by_a_live_process(d.path()));
        assert!(LockFile::acquire_at(lock_path(&d), "desktop").is_ok());
    }
}
